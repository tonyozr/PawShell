//! Tracks top-level application windows with WinEvent hooks.
//!
//! WinEvent hooks work whether or not we are the registered shell, so the
//! same code serves companion mode (next to Explorer) and shell mode. The
//! hooks run out-of-context on a dedicated thread with its own message loop;
//! everything they learn is diffed against the known window set and sent to
//! the UI as [`ShellEvent`]s.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use paw_core::{
    AppId, BackendKind, EventSender, IconData, MenuOpen, ShellEvent, WindowBackend, WindowId,
    WindowInfo,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

use crate::desktops::{self, Place};
use crate::system::hosted_app;
use crate::{from_wide, hwnd, icon, menu, process, programs};

/// Window classes that are never app windows.
const IGNORED_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
];

const TIMER_SWEEP: usize = 1;
/// Set as the user changes virtual desktops: the system has moved the focus
/// by then, if it does.
const TIMER_FOCUS: usize = 2;
const FOCUS_AFTER_MS: u32 = 250;
/// Virtual desktops came, went or were switched.
const WM_DESKTOPS: u32 = WM_APP + 1;

/// Starts the tracking thread. `skip_exes` are lowercase executable names
/// whose windows are ignored (X servers whose windows the X11 backend shows).
pub fn start(events: EventSender, skip_exes: Vec<String>) -> anyhow::Result<Win32Backend> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("paw-win32-tracker".into())
        .spawn(move || {
            // Property stores (windows' AppUserModelIDs) want COM.
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
            };
            let state = Tracker {
                events,
                skip_exes: skip_exes.into_iter().collect(),
                own_pid: unsafe { GetCurrentProcessId() },
                windows: HashMap::new(),
                processes: HashMap::new(),
                marked: HashMap::new(),
                framed: HashMap::new(),
                active: None,
            };
            TRACKER.with(|t| *t.borrow_mut() = Some(state));
            if let Err(err) = unsafe { run_loop(&ready_tx) } {
                log::error!("win32 tracker stopped: {err:#}");
                let _ = ready_tx.send(Err(format!("{err:#}")));
            }
        })?;
    // run_loop reports readiness right before it starts pumping messages.
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Win32Backend { _private: () }),
        Ok(Err(err)) => Err(anyhow::anyhow!(err)),
        Err(_) => Err(anyhow::anyhow!("win32 tracker thread died")),
    }
}

thread_local! {
    static TRACKER: RefCell<Option<Tracker>> = const { RefCell::new(None) };
}

struct ProcessInfo {
    path: PathBuf,
    app: AppId,
    name: String,
}

impl ProcessInfo {
    fn of(path: PathBuf) -> Self {
        ProcessInfo {
            app: AppId::win32_exe(&path.to_string_lossy()),
            name: process::app_display_name(&path),
            path,
        }
    }
}

struct Tracker {
    events: EventSender,
    skip_exes: HashSet<String>,
    own_pid: u32,
    windows: HashMap<isize, WindowInfo>,
    processes: HashMap<u32, Option<ProcessInfo>>,
    /// Programs windows say they belong to; `None`: not to be taken so.
    marked: HashMap<PathBuf, Option<ProcessInfo>>,
    /// Store apps in frames, by their ids.
    framed: HashMap<String, ProcessInfo>,
    active: Option<WindowId>,
}

unsafe fn run_loop(ready: &std::sync::mpsc::Sender<Result<(), String>>) -> anyhow::Result<()> {
    unsafe {
        // A hidden top-level window: receives broadcasts such as
        // WM_SETTINGCHANGE (wallpaper) and drives the periodic sweep.
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(tracker_wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("PawShellTracker"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("PawShellTracker"),
            w!("PawShell"),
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
        SetTimer(Some(window), TIMER_SWEEP, 2000, None);
        let raw = window.0 as usize as u64;
        desktops::watch(move || {
            PostMessageW(Some(hwnd(raw)), WM_DESKTOPS, WPARAM(0), LPARAM(0)).is_ok()
        });

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ];
        for (min, max) in hooks {
            let hook = SetWinEventHook(min, max, None, Some(win_event), 0, 0, flags);
            if hook.is_invalid() {
                anyhow::bail!("SetWinEventHook({min:#x}) failed");
            }
            // Our own process too: the windows of X clients our X server
            // shows (`describe` keeps only those).
            let own = GetCurrentProcessId();
            let hook = SetWinEventHook(
                min,
                max,
                None,
                Some(win_event),
                own,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            if hook.is_invalid() {
                anyhow::bail!("SetWinEventHook({min:#x}, own process) failed");
            }
        }

        let existing = top_level_windows();
        with_tracker(|t| {
            for window in existing {
                t.refresh(window);
            }
            t.set_active(GetForegroundWindow());
        });
        let _ = ready.send(Ok(()));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

fn with_tracker(f: impl FnOnce(&mut Tracker)) {
    TRACKER.with(|t| {
        if let Some(tracker) = t.borrow_mut().as_mut() {
            f(tracker)
        }
    })
}

unsafe extern "system" fn tracker_wndproc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER if wparam.0 == TIMER_SWEEP => {
            with_tracker(Tracker::sweep);
            LRESULT(0)
        }
        WM_DESKTOPS => {
            with_tracker(Tracker::desktops_changed);
            unsafe { SetTimer(Some(window), TIMER_FOCUS, FOCUS_AFTER_MS, None) };
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_FOCUS => {
            let _ = unsafe { KillTimer(Some(window), TIMER_FOCUS) };
            with_tracker(Tracker::desktops_changed);
            focus_desktop();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // A variable set in the system settings (or by an installer):
            // for programs started from now on.
            if lparam.0 != 0
                && unsafe { windows::core::PCWSTR(lparam.0 as *const u16).to_string() }
                    .is_ok_and(|area| area == "Environment")
            {
                crate::session::refresh_environment();
            }
            if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize || wparam.0 == 0 {
                with_tracker(|t| {
                    let _ = t.events.try_send(ShellEvent::AppearanceChanged);
                });
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if window.is_invalid() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    with_tracker(|t| match event {
        EVENT_SYSTEM_FOREGROUND => {
            t.refresh(window);
            t.set_active(window);
        }
        EVENT_OBJECT_DESTROY => t.remove(window),
        EVENT_SYSTEM_MINIMIZESTART => {
            t.refresh(window);
            // The active window went down: whatever is in front now (often
            // nothing, or the desktop) is active.
            if t.active
                .is_some_and(|id| id.raw == window.0 as isize as u64)
            {
                t.set_active(unsafe { GetForegroundWindow() });
            }
        }
        _ => t.refresh(window),
    });
}

impl Tracker {
    fn send(&self, event: ShellEvent) {
        // The UI owns the receiver; if it is gone we are shutting down.
        let _ = self.events.try_send(event);
    }

    fn sweep(&mut self) {
        let dead: Vec<isize> = self
            .windows
            .keys()
            .copied()
            .filter(|&h| unsafe { !IsWindow(Some(HWND(h as *mut _))).as_bool() })
            .collect();
        for h in dead {
            self.remove(HWND(h as *mut _));
        }
        // A Store app's frame shown before its app is in it (Settings, for
        // a second or so) was taken for ApplicationFrameHost's own: nothing
        // tells when the app moves in, so look again. Nor when a window
        // says which app it is of, which may be after it is shown.
        let unsettled: Vec<isize> = self
            .windows
            .iter()
            .filter(|&(&h, info)| {
                info.exe_path.as_ref().is_some_and(|path| {
                    path.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
                        || other_program(HWND(h as *mut _), path).is_some()
                        || (!info.app.is_win32_app() && hosted_app(h as usize as u64).is_some())
                })
            })
            .map(|(&h, _)| h)
            .collect();
        for h in unsettled {
            self.refresh(HWND(h as *mut _));
        }
        let live: HashSet<u32> = self
            .windows
            .keys()
            .map(|&h| process::window_pid(HWND(h as *mut _)))
            .collect();
        self.processes.retain(|pid, _| live.contains(pid));
    }

    /// Which windows are here is not told of each: a minimized one may stay
    /// as it was.
    fn desktops_changed(&mut self) {
        let known: Vec<isize> = self.windows.keys().copied().collect();
        for h in known {
            self.refresh(HWND(h as *mut _));
        }
    }

    fn remove(&mut self, window: HWND) {
        if let Some(info) = self.windows.remove(&(window.0 as isize)) {
            if self.active == Some(info.id) {
                self.active = None;
                self.send(ShellEvent::ActiveChanged {
                    backend: BackendKind::Win32,
                    window: None,
                });
            }
            self.send(ShellEvent::WindowRemoved(info.id));
        }
    }

    fn refresh(&mut self, window: HWND) {
        let key = window.0 as isize;
        match self.describe(window) {
            Some(info) => {
                if self.windows.get(&key) != Some(&info) {
                    let is_new = self.windows.insert(key, info.clone()).is_none();
                    self.send(ShellEvent::WindowUpserted(info));
                    if is_new {
                        crate::taskbar::button_created(window);
                    }
                    // Focus often arrives before the window becomes visible
                    // (and thus eligible); catch up now.
                    if is_new && unsafe { GetForegroundWindow() } == window {
                        self.set_active(window);
                    }
                }
            }
            None => self.remove(window),
        }
    }

    fn set_active(&mut self, foreground: HWND) {
        // The desktop in front (our shell window, or nothing at all, or a
        // minimized window): no app is active, as when the Finder is.
        let desktop = foreground.0.is_null()
            || foreground == unsafe { GetShellWindow() }
            || unsafe { IsIconic(foreground) }.as_bool();
        if desktop {
            if self.active.is_some() {
                self.active = None;
                self.send(ShellEvent::ActiveChanged {
                    backend: BackendKind::Win32,
                    window: None,
                });
            }
            return;
        }
        let mut candidate = foreground;
        if !self.windows.contains_key(&(candidate.0 as isize)) {
            candidate = unsafe { GetAncestor(foreground, GA_ROOTOWNER) };
        }
        let active = self
            .windows
            .get(&(candidate.0 as isize))
            .map(|info| info.id);
        // Focus moving into our own windows (dock, menu bar) must not make
        // the active app look inactive.
        if active.is_none() && process::window_pid(foreground) == self.own_pid {
            return;
        }
        if active != self.active {
            self.active = active;
            self.send(ShellEvent::ActiveChanged {
                backend: BackendKind::Win32,
                window: active,
            });
        }
    }

    /// `Some` if `window` belongs in the dock.
    fn describe(&mut self, window: HWND) -> Option<WindowInfo> {
        let elsewhere = match app_window(window)? {
            Place::Here => false,
            Place::Elsewhere => true,
            Place::Hidden => return None,
        };
        let pid = process::window_pid(window);
        // X clients' windows our X server shows: in this process, or in
        // `pawx` run on its own. Our other windows are the shell's.
        let x11_host = pid == self.own_pid
            || self.process(pid).is_some_and(|p| {
                p.path
                    .file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("pawx.exe"))
            });
        if x11_host && let Some(class) = x11_class(window) {
            return Some(WindowInfo {
                id: WindowId {
                    backend: BackendKind::Win32,
                    raw: window.0 as usize as u64,
                },
                app: AppId::x11_class(&class),
                app_name: class,
                title: window_title(window),
                minimized: unsafe { IsIconic(window).as_bool() },
                elsewhere,
                exe_path: None,
            });
        }
        if pid == self.own_pid {
            // The shell's own app windows (Settings): their title names them.
            if !crate::shell_role::is_marked_app_window(window) {
                return None;
            }
            let title = window_title(window);
            return Some(WindowInfo {
                id: WindowId {
                    backend: BackendKind::Win32,
                    raw: window.0 as usize as u64,
                },
                app: AppId(format!("pawshell:{}", title.to_lowercase())),
                app_name: title.clone(),
                title,
                minimized: unsafe { IsIconic(window).as_bool() },
                elsewhere,
                exe_path: None,
            });
        }
        let host_path = self.process(pid)?.path.clone();
        // A Store app's frame says whose it is from the start; the app itself
        // is in it only a second later, and not while it is minimized.
        if let Some(framed) = frame_app(window, &host_path).and_then(|id| self.framed(&id)) {
            return Some(WindowInfo {
                id: WindowId {
                    backend: BackendKind::Win32,
                    raw: window.0 as usize as u64,
                },
                app: framed.app.clone(),
                app_name: framed.name.clone(),
                title: window_title(window),
                minimized: unsafe { IsIconic(window).as_bool() },
                elsewhere,
                exe_path: Some(framed.path.clone()),
            });
        }
        let app_pid = process::effective_pid(window, pid, &host_path);
        let process = self.process(app_pid)?;
        let (mut app, mut app_name, mut exe_path) = (
            process.app.clone(),
            process.name.clone(),
            process.path.clone(),
        );
        let exe_name = exe_path
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if self.skip_exes.contains(&exe_name) {
            return None;
        }
        // An app inside another's program.
        if let Some(hosted) = hosted_app(window.0 as usize as u64) {
            let title = window_title(window);
            return Some(WindowInfo {
                id: WindowId {
                    backend: BackendKind::Win32,
                    raw: window.0 as usize as u64,
                },
                app: hosted.app,
                app_name: hosted.name.unwrap_or_else(|| title.clone()),
                title,
                minimized: unsafe { IsIconic(window).as_bool() },
                elsewhere,
                exe_path: Some(hosted.program),
            });
        }
        // One of several programs that make up an app (Steam's windows are
        // its web helper's): grouped as the taskbar does.
        if let Some(marked) = self.marked(window, &exe_path) {
            app = marked.app.clone();
            app_name = marked.name.clone();
            exe_path = marked.path.clone();
        }
        Some(WindowInfo {
            id: WindowId {
                backend: BackendKind::Win32,
                raw: window.0 as usize as u64,
            },
            app,
            app_name,
            title: window_title(window),
            minimized: unsafe { IsIconic(window).as_bool() },
            elsewhere,
            exe_path: Some(exe_path),
        })
    }

    fn process(&mut self, pid: u32) -> Option<&ProcessInfo> {
        self.processes
            .entry(pid)
            .or_insert_with(|| {
                let path = process::image_path(pid)?;
                Some(ProcessInfo::of(path))
            })
            .as_ref()
    }

    /// The Store app of this id.
    fn framed(&mut self, id: &str) -> Option<&ProcessInfo> {
        // An update moves its program.
        if (self.framed.get(id)).is_none_or(|known| !known.path.is_file()) {
            let program = crate::apps::packaged_executable(id)?;
            self.framed.insert(id.to_string(), ProcessInfo::of(program));
        }
        self.framed.get(id)
    }

    /// The app a window of `path`'s process says it is of, if another.
    fn marked(&mut self, window: HWND, path: &Path) -> Option<&ProcessInfo> {
        let program = other_program(window, path)?;
        self.marked
            .entry(program)
            .or_insert_with_key(|program| {
                programs::tells(program).then(|| ProcessInfo::of(program.clone()))
            })
            .as_ref()
    }
}

/// The id of the Store app a frame of ApplicationFrameHost's (`host`) is for.
fn frame_app(window: HWND, host: &Path) -> Option<String> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    process::is_frame_host(host)
        .then(|| crate::system::window_property(window, &PKEY_AppUserModel_ID))?
}

/// The program a window says it is of, if not `path`, its process's.
fn other_program(window: HWND, path: &Path) -> Option<PathBuf> {
    crate::system::marked_program(window)
        .filter(|p| !p.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
}

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn visit(window: HWND, lparam: LPARAM) -> BOOL {
        unsafe { (*(lparam.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    let mut list = Vec::new();
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut list as *mut Vec<HWND> as isize)) };
    list
}

/// Every window that belongs in the dock.
pub(crate) fn app_windows() -> Vec<HWND> {
    let mut list = top_level_windows();
    list.retain(|&w| is_app_window(w));
    list
}

/// The icon a window has now, for apps that draw onto it. Not where the dock
/// shows the window's icon anyway.
pub(crate) fn badged_icon(window: HWND) -> Option<IconData> {
    if !is_app_window(window)
        || x11_class(window).is_some()
        || crate::shell_role::is_marked_app_window(window)
    {
        return None;
    }
    icon::window_hicon(window)
}

/// The app of a window our own X server shows for an X client: its
/// AppUserModelID is `PawShell.X11.<class>` (the taskbar gives it a button
/// of its own by that), its relaunch name the class as the client wrote it.
fn x11_class(window: HWND) -> Option<String> {
    use crate::system::window_property;
    use windows::Win32::Storage::EnhancedStorage::{
        PKEY_AppUserModel_ID, PKEY_AppUserModel_RelaunchDisplayNameResource,
    };
    let id = window_property(window, &PKEY_AppUserModel_ID)?;
    let class = id.strip_prefix("PawShell.X11.")?.to_string();
    Some(window_property(window, &PKEY_AppUserModel_RelaunchDisplayNameResource).unwrap_or(class))
}

fn window_title(window: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(window, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn class_name(window: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(window, &mut buf) } as usize;
    from_wide(&buf[..n])
}

/// Windows leaves the keyboard with the shell after a change of desktops
/// (its own shell hands it on): the topmost window there gets it, as when
/// one is closed. An empty desktop keeps none.
fn focus_desktop() {
    let shell = process::window_pid(unsafe { GetShellWindow() });
    // Next to Explorer this is its business.
    if shell == unsafe { GetCurrentProcessId() } {
        hand_focus_on(shell);
    }
}

/// Gives the focus to the topmost window here if it is with the process
/// `shell` or nobody.
#[doc(hidden)]
pub fn hand_focus_on(shell: u32) {
    let foreground = unsafe { GetForegroundWindow() };
    let lost = foreground.is_invalid()
        || (process::window_pid(foreground) == shell && !is_app_window(foreground))
        || desktops::place(foreground.0 as usize as u64) != Place::Here;
    if !lost {
        return;
    }
    let next = top_level_windows()
        .into_iter()
        .find(|&w| app_window(w) == Some(Place::Here) && !unsafe { IsIconic(w) }.as_bool());
    if let Some(next) = next {
        activate(next);
    }
}

pub(crate) fn is_app_window(window: HWND) -> bool {
    app_window(window).is_some_and(|place| place != Place::Hidden)
}

/// The classic taskbar rules, and where DWM has a window that passes them.
fn app_window(window: HWND) -> Option<Place> {
    let listed = unsafe {
        if !IsWindowVisible(window).as_bool() || GetAncestor(window, GA_ROOT) != window {
            return None;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(window, GWL_EXSTYLE) as u32);
        let app_window = ex.contains(WS_EX_APPWINDOW);
        if ex.contains(WS_EX_TOOLWINDOW) && !app_window {
            return None;
        }
        if ex.contains(WS_EX_NOACTIVATE) && !app_window {
            return None;
        }
        let owner = GetWindow(window, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && !app_window {
            return None;
        }
        let class = class_name(window);
        !IGNORED_CLASSES.contains(&class.as_str())
    };
    listed.then(|| desktops::place(window.0 as usize as u64))
}

/// Commands for Win32 windows. Stateless: everything goes through the HWND.
pub struct Win32Backend {
    _private: (),
}

impl WindowBackend for Win32Backend {
    fn kind(&self) -> BackendKind {
        BackendKind::Win32
    }

    fn activate(&self, window: WindowId) {
        activate(hwnd(window.raw));
    }

    fn minimize(&self, window: WindowId) {
        unsafe {
            let _ = ShowWindowAsync(hwnd(window.raw), SW_MINIMIZE);
        }
    }

    fn close(&self, window: WindowId) {
        unsafe {
            let _ = PostMessageW(Some(hwnd(window.raw)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    fn force_quit(&self, window: WindowId) {
        let h = hwnd(window.raw);
        // Its process is another app's: only the window can go.
        if hosted_app(window.raw).is_some() {
            self.close(window);
            return;
        }
        let host_pid = process::window_pid(h);
        // A Store app's frame belongs to ApplicationFrameHost: end the app,
        // which is not in it while minimized. Never the host: it has the
        // other apps' frames too.
        if let Some(host) = process::image_path(host_pid)
            && process::is_frame_host(&host)
            && process::effective_pid(h, host_pid, &host) == host_pid
        {
            if let Some(program) =
                frame_app(h, &host).and_then(|id| crate::apps::packaged_executable(&id))
            {
                programs::quit(&program, true);
            }
            // The system may have frozen it, which `quit` passes over.
            self.close(window);
            return;
        }
        let pid = process::image_path(host_pid)
            .map(|path| process::effective_pid(h, host_pid, &path))
            .unwrap_or(host_pid);
        if !process::terminate(pid) {
            log::warn!("cannot end process {pid}");
        }
    }

    fn press_button(&self, window: WindowId, button: u32) {
        crate::taskbar::press(hwnd(window.raw), button);
    }

    fn is_hung(&self, window: WindowId) -> bool {
        unsafe { IsHungAppWindow(hwnd(window.raw)).as_bool() }
    }

    fn window_icon(&self, window: WindowId, size: u32) -> Option<IconData> {
        let h = hwnd(window.raw);
        // An X client's, or one of the shell's own app windows: the icon
        // given to the window, not the process's.
        if x11_class(h).is_some() || crate::shell_role::is_marked_app_window(h) {
            return icon::window_hicon(h);
        }
        if let Some(app) = hosted_app(window.raw) {
            // Its own, or its Apps folder entry's.
            let path = app.icon.unwrap_or(app.program);
            return icon::file_icon(&path, size).or_else(|| icon::window_hicon(h));
        }
        let host_pid = process::window_pid(h);
        if let Some(icon) = process::image_path(host_pid)
            .and_then(|host| frame_app(h, &host))
            .and_then(|id| icon::app_id_icon(&id, size))
        {
            return Some(icon);
        }
        let pid = process::image_path(host_pid)
            .map(|path| process::effective_pid(h, host_pid, &path))
            .unwrap_or(host_pid);
        // The app's it says it is of, as it is grouped.
        let marked = process::image_path(pid)
            .and_then(|path| other_program(h, &path))
            .filter(|program| programs::tells(program));
        if let Some(icon) = marked.and_then(|program| icon::file_icon(&program, size)) {
            return Some(icon);
        }
        icon::packaged_app_icon(pid, size)
            .or_else(|| icon::file_icon(&process::image_path(pid)?, size))
            .or_else(|| icon::window_hicon(h))
    }

    fn menu_titles(&self, window: WindowId) -> Vec<String> {
        menu::titles(hwnd(window.raw))
    }

    fn menu_items(&self, window: WindowId, index: usize) -> MenuOpen {
        menu::items(hwnd(window.raw), index)
    }

    fn invoke_menu(&self, window: WindowId, command: u64) {
        if !crate::menu_extras::invoke(hwnd(window.raw), command) {
            menu::invoke(hwnd(window.raw), command);
        }
    }

    fn menu_all(&self, window: WindowId) -> Vec<paw_core::MenuItem> {
        menu::all(hwnd(window.raw))
    }

    fn menu_extras(&self, window: WindowId) -> paw_core::MenuExtras {
        let h = hwnd(window.raw);
        let host_pid = process::window_pid(h);
        // UWP apps: the frame's menu, the hosted app's executable.
        let exe = process::image_path(host_pid).and_then(|path| {
            let pid = process::effective_pid(h, host_pid, &path);
            if pid == host_pid {
                Some(path)
            } else {
                process::image_path(pid)
            }
        });
        crate::menu_extras::extras(h, exe.as_deref())
    }

    fn zoom(&self, window: WindowId) {
        let h = hwnd(window.raw);
        unsafe {
            let show = if IsZoomed(h).as_bool() {
                SW_RESTORE
            } else {
                SW_MAXIMIZE
            };
            let _ = ShowWindowAsync(h, show);
        }
    }

    fn app_help(&self, window: WindowId) {
        let h = hwnd(window.raw);
        activate(h);
        // F1, typed into the app once it has the focus.
        std::thread::spawn(|| {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_F1,
            };
            std::thread::sleep(std::time::Duration::from_millis(150));
            let key = |flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_F1,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            unsafe {
                SendInput(
                    &[key(Default::default()), key(KEYEVENTF_KEYUP)],
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
        });
    }

    fn menu_search(&self, window: WindowId) -> Vec<paw_core::MenuSearchEntry> {
        menu::search_entries(hwnd(window.raw))
    }
}

/// Apply an X11 map/iconify request. ShowWindow returns the previous
/// visibility, so check the actual state before trying the system menu.
pub fn set_minimized(raw: u64, minimized: bool) {
    let window = hwnd(raw);
    unsafe {
        if !IsWindow(Some(window)).as_bool() || IsIconic(window).as_bool() == minimized {
            return;
        }
        let (show, command) = if minimized {
            (SW_MINIMIZE, SC_MINIMIZE)
        } else {
            (SW_RESTORE, SC_RESTORE)
        };
        let _ = ShowWindow(window, show);
        if IsWindow(Some(window)).as_bool() && IsIconic(window).as_bool() != minimized {
            let _ = PostMessageW(
                Some(window),
                WM_SYSCOMMAND,
                WPARAM(command as usize),
                LPARAM(0),
            );
        }
    }
}

/// A window may still be mapped behind another stage. Raise it without
/// changing its geometry or maximized state, even if focus is refused.
pub fn present_window(raw: u64) -> bool {
    let window = hwnd(raw);
    // Windows goes to its desktop.
    if desktops::place(raw) == Place::Elsewhere {
        desktops::without_sliding();
    }
    set_minimized(raw, false);
    unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return false;
        }
        let _ = SetWindowPos(
            window,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
        SetForegroundWindow(window).as_bool()
    }
}

/// Brings a window to the foreground, working around the foreground lock
/// that applies while we are not the shell.
pub(crate) fn activate(window: HWND) {
    unsafe {
        if present_window(window.0 as u64) || !IsWindow(Some(window)).as_bool() {
            return;
        }
        let foreground = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(foreground, None);
        let our_thread = GetCurrentThreadId();
        let attached =
            fg_thread != our_thread && AttachThreadInput(our_thread, fg_thread, true).as_bool();
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        if attached {
            let _ = AttachThreadInput(our_thread, fg_thread, false);
        }
    }
}
