//! Save classic Win32 menus in the shell process. Only the application owns
//! the handles. Normal shutdown restores them. A crash loses this mapping.
use crate::{hwnd, menu, process};
use std::{collections::BTreeMap, sync::Mutex};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    UI::WindowsAndMessaging::*,
};

// Don't try to work across elevation boundaries. Unknown means ineligible.
fn unelevated(pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        if opened.is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut bytes = 0;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        );
        let _ = CloseHandle(token);
        result.is_ok() && elevation.TokenIsElevated == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bar {
    raw: u64,
    pid: u32,
    tid: u32,
    class: u32,
    menu: usize,
}
impl Bar {
    fn handle(self) -> HMENU {
        HMENU(self.menu as *mut _)
    }
    fn matches(self) -> bool {
        self.same_window() && unsafe { IsMenu(self.handle()) }.as_bool()
    }
    fn same_window(self) -> bool {
        let w = hwnd(self.raw);
        let mut pid = 0;
        unsafe {
            IsWindow(Some(w)).as_bool()
                && GetAncestor(w, GA_ROOT) == w
                && GetWindowThreadProcessId(w, Some(&mut pid)) == self.tid
                && pid == self.pid
                && GetClassLongW(w, GCW_ATOM) == self.class
        }
    }
    fn capture(raw: u64) -> Option<Self> {
        let w = hwnd(raw);
        let pid = process::window_pid(w);
        #[cfg(not(test))]
        if pid == std::process::id()
            || unsafe { !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() }
        {
            return None;
        }
        if pid == 0 || !unelevated(pid) || unsafe { IsHungAppWindow(w).as_bool() } {
            return None;
        }
        let bar = unsafe {
            Self {
                raw,
                pid,
                tid: GetWindowThreadProcessId(w, None),
                class: GetClassLongW(w, GCW_ATOM),
                menu: GetMenu(w).0 as usize,
            }
        };
        (bar.class != 0 && bar.matches() && menu::supported(bar.handle(), 0)).then_some(bar)
    }
    fn restore(self) {
        let w = hwnd(self.raw);
        if !self.matches() || !unsafe { GetMenu(w) }.is_invalid() {
            return;
        }
        // The application may have installed a replacement during the probe.
        if !responsive(w) {
            log::warn!("Cannot restore menu for unresponsive window {w:?}");
        } else if self.matches()
            && unsafe { GetMenu(w) }.is_invalid()
            && let Err(error) = unsafe { SetMenu(w, Some(self.handle())) }
        {
            log::warn!("Could not restore native menu for {w:?}: {error}");
        }
    }
}

// SetMenu itself is synchronous. Skip windows already unable to process
// messages. This is a one-off check before a change, not a periodic poll.
fn responsive(w: HWND) -> bool {
    unsafe {
        !IsHungAppWindow(w).as_bool()
            && SendMessageTimeoutW(
                w,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                100,
                None,
            )
            .0 != 0
    }
}

// The displayed titles outlive a temporarily restored or replaced HMENU.
// Only bars contains handles eligible for restoration.
struct Presentation {
    owner: Bar,
    titles: Vec<String>,
    failed: bool,
}

struct State {
    attempted: Option<u64>,
    displayed: Option<Presentation>,
    bars: BTreeMap<u64, Bar>,
}
static STATE: Mutex<State> = Mutex::new(State {
    attempted: None,
    displayed: None,
    bars: BTreeMap::new(),
});

// Never hold the map lock across calls into another window's thread.
pub fn restore_all() {
    let bars = {
        let mut state = STATE.lock().unwrap();
        state.attempted = None;
        state.displayed = None;
        std::mem::take(&mut state.bars)
    };
    for bar in bars.into_values() {
        bar.restore();
    }
}

pub fn forget(raw: u64) {
    let bar = {
        let mut state = STATE.lock().unwrap();
        if state.attempted == Some(raw) {
            state.attempted = None;
            state.displayed = None;
        }
        state.bars.remove(&raw)
    };
    if let Some(bar) = bar {
        bar.restore();
    }
}

pub(crate) fn fail(w: HWND) {
    // Don't detach again on the very next redraw after a failed menu read.
    let bar = {
        let mut state = STATE.lock().unwrap();
        if let Some(p) = state.displayed.as_mut().filter(|p| hwnd(p.owner.raw) == w) {
            p.failed = true;
        }
        state.bars.remove(&(w.0 as u64))
    };
    if let Some(bar) = bar {
        bar.restore();
    }
}

/// Detach once the active menu is mirrored. Focus changes only affect the
/// next candidate, never the bars already saved for other windows.
pub fn present<'a>(active: Option<u64>, titles: impl Iterator<Item = &'a str> + Clone) {
    {
        let mut state = STATE.lock().unwrap();
        if state.attempted == active {
            // Track actual label changes without touching the application on redraw.
            if let Some(p) = state.displayed.as_mut()
                && !p.titles.iter().map(String::as_str).eq(titles.clone())
            {
                p.titles = titles.map(str::to_owned).collect();
            }
            return;
        }
        state.displayed = None;
        // A PawShell popup can still own focus as the setting changes.
        // Wait for the app to regain it before counting this as an attempt.
        #[cfg(not(test))]
        if active.is_some_and(|raw| unsafe { GetForegroundWindow() } != hwnd(raw)) {
            state.attempted = None;
            return;
        }
        state.attempted = active;
    }
    let Some(raw) = active else { return };
    let w = hwnd(raw);
    let existing = saved(w);
    let Some(bar) = existing.or_else(|| Bar::capture(raw)) else {
        return;
    };
    let labels: Vec<_> = menu::top_level(bar.handle())
        .into_iter()
        .map(|(_, s)| s)
        .collect();
    if !labels.iter().map(String::as_str).eq(titles) {
        fail(w);
        return;
    }
    STATE.lock().unwrap().displayed = Some(Presentation {
        owner: bar,
        titles: labels,
        failed: false,
    });
    if existing.is_none() {
        detach(bar, false);
    }
}

fn detach(bar: Bar, popup: bool) {
    let raw = bar.raw;
    let w = hwnd(raw);
    if !responsive(w) || !bar.matches() || unsafe { GetMenu(w) } != bar.handle() {
        return;
    }
    if !cfg!(test) {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground != w && !(popup && process::window_pid(foreground) == std::process::id()) {
            return;
        }
    }
    if unsafe { SetMenu(w, None) }.is_ok() {
        STATE.lock().unwrap().bars.insert(raw, bar);
    }
}

/// Opening a title is a new attempt. A repaint alone must never undo fail-open.
pub(crate) fn begin_popup(w: HWND, titles: &[(u32, String)]) -> bool {
    if let Some(p) = STATE
        .lock()
        .unwrap()
        .displayed
        .as_mut()
        .filter(|p| hwnd(p.owner.raw) == w)
    {
        if !titles.iter().map(|(_, label)| label).eq(&p.titles) {
            return false;
        }
        p.failed = false;
    }
    true
}

/// Native menu changes can also follow activation when the last GPUI
/// popup closes. Don't rearm a failed read or reuse a previous root.
pub fn popup_closed(raw: u64) {
    let w = hwnd(raw);
    if let Some(root) = resolve(w) {
        finish_popup(w, root);
    }
}

/// The app may have called SetMenu in any of the three menu callbacks.
/// Revalidate the actual attached root after WM_UNINITMENUPOPUP, including
/// the currently displayed title order and the full dynamic menu tree.
pub(crate) fn finish_popup(w: HWND, root: HMENU) {
    if unsafe { GetMenu(w) }.is_invalid() {
        return;
    }
    let (owner, titles) = {
        let state = STATE.lock().unwrap();
        let Some(p) = state
            .displayed
            .as_ref()
            .filter(|p| hwnd(p.owner.raw) == w && !p.failed)
        else {
            return;
        };
        (p.owner, p.titles.clone())
    };
    if !owner.same_window() {
        return;
    }
    let Some(bar) = Bar::capture(owner.raw) else {
        return;
    };
    if bar.handle() == root && menu::top_level(root).iter().map(|(_, s)| s).eq(&titles) {
        detach(bar, true);
    }
}

fn saved(w: HWND) -> Option<Bar> {
    let raw = w.0 as u64;
    let bar = *STATE.lock().unwrap().bars.get(&raw)?;
    if bar.matches() && unsafe { GetMenu(w) }.is_invalid() {
        return Some(bar);
    }
    // A replacement belongs to the application. Retire our copy permanently.
    let mut state = STATE.lock().unwrap();
    if state.bars.get(&raw) == Some(&bar) {
        state.bars.remove(&raw);
    }
    None
}

// Dynamic commands can change in WM_INITMENUPOPUP. Recheck on use only.
pub(crate) fn check_popup(w: HWND, popup: HMENU) {
    let mirrored = STATE
        .lock()
        .unwrap()
        .displayed
        .as_ref()
        .is_some_and(|p| hwnd(p.owner.raw) == w);
    if (mirrored || saved(w).is_some()) && !menu::supported(popup, 1) {
        fail(w);
    }
}

pub(crate) fn resolve(w: HWND) -> Option<HMENU> {
    let menu = saved(w).map_or_else(|| unsafe { GetMenu(w) }, Bar::handle);
    (!menu.is_invalid() && unsafe { IsMenu(menu) }.as_bool()).then_some(menu)
}

pub(crate) fn can_post(w: HWND) -> bool {
    let raw = w.0 as u64;
    let tracked = STATE.lock().unwrap().bars.contains_key(&raw);
    !tracked || saved(w).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows::{
        Win32::{
            Foundation::{LPARAM, LRESULT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
        },
        core::w,
    };
    static LAST: AtomicUsize = AtomicUsize::new(0);
    static SERIAL: Mutex<()> = Mutex::new(());
    static ATTACH_AT: AtomicUsize = AtomicUsize::new(0);
    static ATTACH_MENU: AtomicUsize = AtomicUsize::new(0);

    fn attach_on(message: u32, root: HMENU) {
        ATTACH_MENU.store(root.0 as usize, Ordering::SeqCst);
        ATTACH_AT.store(message as usize, Ordering::SeqCst);
    }

    unsafe extern "system" fn proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            if msg != 0
                && ATTACH_AT
                    .compare_exchange(msg as usize, 0, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                let root = HMENU(ATTACH_MENU.load(Ordering::SeqCst) as *mut _);
                let _ = SetMenu(w, Some(root));
            }
            match msg {
                WM_INITMENUPOPUP => {
                    LAST_POPUP.store(wp.0, Ordering::SeqCst);
                    let _ = ModifyMenuW(
                        HMENU(wp.0 as *mut _),
                        0,
                        MF_BYPOSITION | MF_STRING,
                        731,
                        w!("Dynamic"),
                    );
                    LRESULT(0)
                }
                WM_COMMAND => {
                    LAST.store(wp.0, Ordering::SeqCst);
                    LRESULT(0)
                }
                _ => DefWindowProcW(w, msg, wp, lp),
            }
        }
    }
    #[test]
    fn unresponsive_window_is_skipped() {
        // This fixture owns the window and deliberately does not pump
        // messages while a different thread tries the one-off preflight.
        unsafe {
            let w = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let raw = w.0 as u64;
            let responds = std::thread::spawn(move || responsive(hwnd(raw)))
                .join()
                .unwrap();
            DestroyWindow(w).unwrap();
            assert!(!responds);
        }
    }

    static LAST_POPUP: AtomicUsize = AtomicUsize::new(0);

    fn test_bar() -> HMENU {
        unsafe {
            let root = CreateMenu().unwrap();
            for label in [w!("&File"), w!("&Edit"), w!("&View")] {
                let popup = CreatePopupMenu().unwrap();
                AppendMenuW(popup, MF_STRING, 42, w!("Item")).unwrap();
                AppendMenuW(root, MF_POPUP, popup.0 as usize, label).unwrap();
            }
            root
        }
    }

    #[test]
    fn hover_revalidates_without_focus_change() {
        let _serial = SERIAL.lock().unwrap();
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: w!("PawMenuHover"),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let root = test_bar();
            let w = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("PawMenuHover"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                300,
                200,
                None,
                Some(root),
                Some(instance.into()),
                None,
            )
            .unwrap();
            let show = || present(Some(w.0 as u64), ["File", "Edit", "View"].into_iter());
            show();
            assert!(GetMenu(w).is_invalid());
            for (index, message) in [
                (0, WM_INITMENU),
                (1, WM_INITMENUPOPUP),
                (2, WM_UNINITMENUPOPUP),
                (1, WM_INITMENU),
                (0, WM_INITMENUPOPUP),
            ] {
                attach_on(message, root);
                assert!(
                    matches!(menu::items(w,index),paw_core::MenuOpen::Items(v) if !v.is_empty())
                );
                show();
                assert!(GetMenu(w).is_invalid(), "native bar after {message:#x}");
            }

            // The application replaces its entire bar in WM_INITMENU.
            let replacement = test_bar();
            attach_on(WM_INITMENU, replacement);
            assert!(matches!(menu::items(w,1),paw_core::MenuOpen::Items(v) if !v.is_empty()));
            assert_eq!(
                LAST_POPUP.load(Ordering::SeqCst),
                GetSubMenu(replacement, 1).0 as usize
            );
            assert!(GetMenu(w).is_invalid());
            DestroyMenu(root).unwrap();

            let next = test_bar();
            attach_on(WM_INITMENUPOPUP, next);
            assert!(matches!(menu::items(w,2), paw_core::MenuOpen::Items(v) if !v.is_empty()));
            assert_eq!(
                LAST_POPUP.load(Ordering::SeqCst),
                GetSubMenu(next, 2).0 as usize
            );
            assert!(GetMenu(w).is_invalid());
            DestroyMenu(replacement).unwrap();
            let replacement = next;

            // A failed read must remain open on redraw. The next valid
            // title interaction may recover without switching applications.
            assert!(matches!(menu::items(w, 99), paw_core::MenuOpen::Nothing));
            show();
            popup_closed(w.0 as u64);
            assert_eq!(GetMenu(w), replacement);
            assert!(matches!(menu::items(w, 2), paw_core::MenuOpen::Items(_)));
            assert!(GetMenu(w).is_invalid());
            SetMenu(w, Some(replacement)).unwrap();
            popup_closed(w.0 as u64);
            assert!(GetMenu(w).is_invalid());

            // A new bar may have identical labels but require WM_MENUCOMMAND.
            let unsupported = test_bar();
            let style = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_STYLE,
                dwStyle: MNS_NOTIFYBYPOS,
                ..Default::default()
            };
            SetMenuInfo(unsupported, &style).unwrap();
            attach_on(WM_UNINITMENUPOPUP, unsupported);
            let _ = menu::items(w, 0);
            popup_closed(w.0 as u64);
            assert_eq!(GetMenu(w), unsupported);
            DestroyMenu(replacement).unwrap();

            // Even a readable bar must match the titles currently on screen.
            let different = test_bar();
            AppendMenuW(different, MF_STRING, 100, w!("Another")).unwrap();
            attach_on(WM_INITMENU, different);
            assert!(matches!(menu::items(w, 1), paw_core::MenuOpen::Nothing));
            popup_closed(w.0 as u64);
            assert_eq!(GetMenu(w), different);
            restore_all();
            assert_eq!(GetMenu(w), different);
            DestroyMenu(unsupported).unwrap();
            DestroyWindow(w).unwrap();
        }
    }

    #[test]
    fn round_trip() {
        let _serial = SERIAL.lock().unwrap();
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: w!("FM"),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let root = CreateMenu().unwrap();
            let pop = CreatePopupMenu().unwrap();
            AppendMenuW(pop, MF_STRING, 123, w!("Initial")).unwrap();
            AppendMenuW(root, MF_POPUP, pop.0 as usize, w!("&File")).unwrap();
            let w = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("FM"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                300,
                200,
                None,
                Some(root),
                Some(instance.into()),
                None,
            )
            .unwrap();
            let raw = w.0 as u64;
            assert_eq!(menu::titles(w), ["File"]);
            assert_eq!(GetMenu(w), root);
            present(Some(raw), ["Stale"].into_iter());
            assert!(STATE.lock().unwrap().bars.is_empty());
            restore_all();
            // A position-based menu cannot be driven with WM_COMMAND.
            let mut style = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_STYLE,
                dwStyle: MNS_NOTIFYBYPOS,
                ..Default::default()
            };
            SetMenuInfo(root, &style).unwrap();
            present(Some(raw), ["File"].into_iter());
            assert!(STATE.lock().unwrap().bars.is_empty());
            assert_eq!(GetMenu(w), root);
            restore_all();
            style.dwStyle = MENUINFO_STYLE(0);
            SetMenuInfo(root, &style).unwrap();
            let original = Bar::capture(raw).unwrap();
            assert!(
                !Bar {
                    pid: original.pid + 1,
                    ..original
                }
                .matches()
            );
            assert!(
                !Bar {
                    class: original.class + 1,
                    ..original
                }
                .matches()
            );
            present(Some(raw), ["File"].into_iter());
            assert_eq!(menu::titles(w), ["File"]);
            assert!(GetMenu(w).is_invalid());
            let paw_core::MenuOpen::Items(items) = menu::items(w, 0) else {
                panic!()
            };
            assert_eq!(items[0].label, "Dynamic");
            assert_eq!(menu::all(w).len(), 1);
            let entries = menu::search_entries(w);
            assert_eq!(entries[0].command, 731);
            menu::invoke(w, entries[0].command);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(w), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            assert_eq!(LAST.load(Ordering::SeqCst), 731);
            let other_root = CreateMenu().unwrap();
            let other_popup = CreatePopupMenu().unwrap();
            AppendMenuW(other_popup, MF_STRING, 456, w!("Copy")).unwrap();
            AppendMenuW(other_root, MF_POPUP, other_popup.0 as usize, w!("&Edit")).unwrap();
            let other = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("FM"),
                None,
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                300,
                200,
                None,
                Some(other_root),
                Some(instance.into()),
                None,
            )
            .unwrap();
            let other_raw = other.0 as u64;
            // Exercise A -> B -> A and a desktop without a foreground menu.
            for (active, title) in [
                (Some(other_raw), Some("Edit")),
                (Some(raw), Some("File")),
                (None, None),
            ] {
                present(active, title.into_iter());
                assert!(GetMenu(w).is_invalid() && GetMenu(other).is_invalid());
                assert_eq!(menu::titles(w), ["File"]);
                assert_eq!(menu::titles(other), ["Edit"]);
            }
            // Both disabling the option and normal exit take this path.
            restore_all();
            assert_eq!(GetMenu(w), root);
            assert_eq!(GetMenu(other), other_root);

            present(Some(raw), ["File"].into_iter());
            assert!(GetMenu(w).is_invalid());
            assert!(matches!(menu::items(w, 10), paw_core::MenuOpen::Nothing));
            assert_eq!(GetMenu(w), root);
            present(Some(raw), ["File"].into_iter());
            assert_eq!(GetMenu(w), root);

            present(Some(other_raw), ["Edit"].into_iter());
            present(Some(raw), ["File"].into_iter());
            assert!(GetMenu(w).is_invalid() && GetMenu(other).is_invalid());
            let replacement = CreateMenu().unwrap();
            SetMenu(w, Some(replacement)).unwrap();
            restore_all();
            assert_eq!(GetMenu(w), replacement);
            assert_eq!(GetMenu(other), other_root);
            assert!(IsMenu(root).as_bool());

            SetMenu(w, Some(root)).unwrap();
            DestroyMenu(replacement).unwrap();
            present(Some(raw), ["File"].into_iter());
            assert!(GetMenu(w).is_invalid());
            DestroyWindow(w).unwrap();
            forget(raw);
            assert!(STATE.lock().unwrap().bars.is_empty());
            // Only the fixture owner destroys its detached menu.
            DestroyMenu(root).unwrap();
            DestroyWindow(other).unwrap();
        }
    }
}
