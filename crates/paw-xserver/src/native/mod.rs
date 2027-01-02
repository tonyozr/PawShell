//! The platform's own windows, as the X server shows them: what X clients
//! see as the root window's children.

#[cfg(windows)]
mod look;
#[cfg(unix)]
mod wayland;
#[cfg(windows)]
mod win32;
#[cfg(unix)]
mod x11;

use std::sync::Arc;

use paw_core::gestures::{Assigned, Swipe};

use crate::xsettings::Look;

/// A rectangle in the platform's screen coordinates (pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w as i32 && y < self.y + self.h as i32
    }
}

/// One top-level window of the platform.
#[derive(Clone, Debug)]
pub struct NativeWindow {
    /// The platform's handle (HWND, Wayland toplevel, CGWindowID...).
    pub id: u64,
    pub title: String,
    /// The program, for WM_CLASS ("firefox").
    pub app: String,
    pub pid: u32,
    /// Where it is on screen (its visible frame).
    pub rect: Rect,
    /// Minimized: unmapped for X.
    pub minimized: bool,
    /// Takes the keyboard focus. An on-screen keyboard does not: it types
    /// into the window that has it. X clients see that in WM_HINTS, and
    /// tools that switch between windows leave such ones alone.
    pub takes_focus: bool,
    /// Of our process: an X client's (the server knows its handle), or
    /// one of the shell's, which X clients are not shown.
    pub own: bool,
}

/// The platform's virtual desktops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktops {
    pub current: u32,
    /// In the user's order; as many as there are.
    pub names: Vec<String>,
    /// Where every monitor has desktops of its own.
    pub own: Option<OwnDesktops>,
}

/// Desktops that are of one monitor each. All are in one list still, as
/// EWMH has them; `Desktops::current` is the one used last. Without this
/// (as on Windows) a desktop spans all monitors, and they change together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnDesktops {
    /// The monitor of each desktop, by its place in `Native::monitors`.
    pub monitors: Vec<usize>,
    /// The desktop each monitor shows.
    pub shown: Vec<u32>,
}

impl Desktops {
    /// Whether a desktop is on some monitor now.
    pub fn is_shown(&self, desktop: u32) -> bool {
        match &self.own {
            Some(own) => own.shown.contains(&desktop),
            None => desktop == self.current,
        }
    }
}

/// What X requests do to a native window.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// Move and/or resize (screen coordinates, visible frame).
    Configure {
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
    },
    /// To the top of the stack.
    Raise,
    /// MapWindow: back from minimized.
    Show,
    /// UnmapWindow: minimized (never hidden for good).
    Minimize,
    /// SetInputFocus.
    Focus,
}

/// Access to the platform's windows. One per platform; `none()` where
/// there is none yet (the server still runs, with an empty screen).
///
/// X clients that list and manage windows (pagers, XStage) are to work the
/// same on every platform, knowing nothing of it: each implementation gives
/// the application windows a taskbar would show, minimized ones too, and
/// does with them what `act` asks. Win32 asks the system
/// (`EnumWindows`), an X display its window manager (EWMH); Wayland would
/// ask its compositor (foreign-toplevel protocols), where a compositor
/// that does not tell places or pixels leaves those out, not the windows.
pub trait Native: Send + Sync {
    /// The whole screen area (all monitors); the X root window covers it.
    fn screen(&self) -> Rect;
    /// The monitors in it, the primary one first.
    fn monitors(&self) -> Vec<Rect> {
        vec![self.screen()]
    }
    /// Top-level windows of the current virtual desktop, bottom to top (X
    /// stacking order).
    fn windows(&self) -> Vec<NativeWindow>;
    /// Those of the other virtual desktops, in the same order.
    fn elsewhere(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    /// The desktop itself (wallpaper and all), by monitor, for
    /// [`Native::window`] and [`Native::capture`].
    fn backdrops(&self) -> Vec<u64> {
        Vec::new()
    }
    /// The docks, likewise.
    fn docks(&self) -> Vec<u64> {
        Vec::new()
    }
    /// One window, on another desktop too.
    fn window(&self, id: u64) -> Option<NativeWindow> {
        self.windows().into_iter().find(|w| w.id == id)
    }
    /// The window with the keyboard focus.
    fn focused(&self) -> Option<u64>;
    /// The pointer, in screen coordinates.
    fn pointer(&self) -> (i32, i32);
    /// The pointer's buttons held down, as X has them in a state mask
    /// (0x100 the first), over whichever window they were pressed: a
    /// window dragged by its title is the window manager's business, and
    /// this is how clients see it go on and end.
    fn buttons(&self) -> u16 {
        0
    }
    /// Moves the pointer (WarpPointer), in screen coordinates.
    fn warp_pointer(&self, _x: i32, _y: i32) {}
    /// Pixels as BGRX rows (4 bytes a pixel, top to bottom), `rect` of the
    /// screen (`window` None, screen coordinates) or of a window's visible
    /// frame (relative to it). Areas outside come back black.
    fn capture(&self, window: Option<u64>, rect: Rect) -> Option<Vec<u8>>;
    /// Whether the fourth byte of a whole window's picture is its outline:
    /// 0 outside its round corners (their colour is as if it were square).
    fn outlines(&self) -> bool {
        false
    }
    fn act(&self, id: u64, action: Action);
    /// The window's icon as `_NET_WM_ICON` has it: width, height, then ARGB
    /// rows, for each size there is. None where it has none, or the
    /// platform does not tell.
    fn icon(&self, _id: u64) -> Option<Vec<u32>> {
        None
    }
    /// Where the window minimizes to and is restored from
    /// (`_NET_WM_ICON_GEOMETRY`: x, y, width, height), as the platform has
    /// it now: a dock may set it as well.
    fn icon_geometry(&self, _id: u64) -> Option<[u32; 4]> {
        None
    }
    /// Sets that, or removes it. False where the platform has no such
    /// thing: the server keeps what clients say, for clients.
    fn set_icon_geometry(&self, _id: u64, _geometry: Option<[u32; 4]>) -> bool {
        false
    }

    /// The virtual desktops; None where the platform has none, or does not
    /// tell.
    fn desktops(&self) -> Option<Desktops> {
        None
    }
    /// The one a window is on; None for all of them.
    fn desktop_of(&self, _id: u64) -> Option<u32> {
        None
    }
    fn switch_desktop(&self, _index: u32) {}
    /// Adds desktops at the end, or removes the last ones.
    fn set_desktop_count(&self, _count: u32) {}
    /// Whether one can be added to a monitor that has its own
    /// ([`Native::add_desktop`]).
    fn adds_to_monitors(&self) -> bool {
        false
    }
    /// Adds one there, by its place in [`Native::monitors`].
    fn add_desktop(&self, _monitor: usize) {}
    /// Whether any of them can be removed, not only the last
    /// ([`Native::remove_desktop`]).
    fn removes_any_desktop(&self) -> bool {
        false
    }
    fn remove_desktop(&self, _index: u32) {}
    /// Whether windows can be moved to other desktops
    /// ([`Native::move_to_desktop`]).
    fn moves_windows(&self) -> bool {
        false
    }
    /// Moves a window there; the desktop shown stays.
    fn move_to_desktop(&self, _id: u64, _index: u32) {}
    /// Calls `changed` (from any thread) when [`Native::desktops`] did.
    fn watch_desktops(&self, _changed: Box<dyn Fn() + Send + Sync>) {}
    /// Whether every window is out of the way of the desktop
    /// (`show_desktop`); None where that cannot be asked for.
    fn showing_desktop(&self) -> Option<bool> {
        None
    }
    fn show_desktop(&self, _show: bool) {}

    // Our own windows (those showing X clients' windows), by the handle
    // the host gives (a window handle; HWND on Windows).

    /// Pixels of an area of one of our windows' client area.
    fn capture_own(&self, _handle: u64, rect: Rect) -> Option<Vec<u8>> {
        let _ = rect;
        None
    }
    /// Calls `moved` (from any thread) with one of our windows' handle and
    /// the place of its client area, whenever that changed. False where the
    /// windows know their places themselves; on Wayland they do not.
    fn watch_places(&self, _moved: Box<dyn Fn(u64, i32, i32) + Send + Sync>) -> bool {
        false
    }
    /// Moves one of our frameless windows (screen coordinates).
    fn place_own(&self, _handle: u64, _x: i32, _y: i32) {}
    /// Puts one of our popups right under another window (its handle, or a
    /// platform window's id); None: over all others again.
    fn stack_own(&self, _handle: u64, _under: Option<u64>) {}
    /// Makes one of our windows frameless at exactly this place and size
    /// (thin ones too: menus' edges, highlight frames).
    fn own_popup(&self, _handle: u64, _rect: Rect, _dock: bool) {}

    /// Gives one of our frameless windows the keyboard, or takes it back:
    /// its client grabbed it (elsewhere the host activates the window).
    fn focus_own(&self, _handle: u64, _on: bool) {}

    /// Keeps one of our windows under the docks.
    fn put_under_docks(&self, _handle: u64) {}

    /// Where one of our windows takes the pointer, from the X client's
    /// SHAPE regions: rectangles of its client area, in X (logical)
    /// pixels; None for all of it. GPUI draws the shape itself; this is
    /// for the clicks outside it, which go to what lies under. `input` is
    /// exact (input within bounding); a platform with no input-only shape
    /// uses `bounding`.
    fn shape_own(&self, _handle: u64, _bounding: Option<&[Rect]>, _input: Option<&[Rect]>) {}

    /// The icon of one of our windows: (width, height, ARGB pixels), in
    /// as many sizes as there are.
    fn set_own_icon(&self, _handle: u64, _icons: &[(u32, u32, Vec<u32>)]) {}

    /// Marks one of our windows as an X client's, of the app `class`
    /// (WM_CLASS): the shell's dock lists it as that app, though our
    /// process owns it.
    fn mark_own(&self, _handle: u64, _class: &str) {}

    /// The clipboard's text, if it holds some.
    fn clipboard_text(&self) -> Option<String> {
        None
    }
    fn set_clipboard_text(&self, _text: &str) {}
    /// Calls `taken` (from any thread) when a program of the host's took
    /// the clipboard over.
    fn watch_clipboard(&self, _taken: Box<dyn Fn() + Send + Sync>) {}

    /// Whether there is a touchpad that swipes are told of
    /// ([`Native::watch_swipes`]).
    fn has_touchpad(&self) -> bool {
        false
    }
    /// What the platform's own settings give swipes on the touchpad; None
    /// where there is no touchpad, or nothing that says.
    fn assigned_swipes(&self) -> Option<Vec<Assigned>> {
        None
    }
    /// Calls `swiped` (from any thread) with every step of a swipe of
    /// several fingers, and `changed` when [`Native::assigned_swipes`] may
    /// have.
    fn watch_swipes(
        &self,
        _swiped: Box<dyn Fn(Swipe) + Send + Sync>,
        _changed: Box<dyn Fn() + Send + Sync>,
    ) {
    }

    /// The look X clients are told of (XSETTINGS, `Xft.dpi`).
    fn look(&self) -> Look {
        Look::default()
    }
    /// Calls `changed` (from any thread) whenever [`Native::look`] may
    /// have changed: theme, accent, DPI or font smoothing.
    fn watch_look(&self, _changed: Box<dyn Fn() + Send + Sync>) {}
}

/// The windows of the platform this runs on.
pub fn platform() -> Arc<dyn Native> {
    #[cfg(windows)]
    {
        Arc::new(win32::Win32Windows)
    }
    #[cfg(not(windows))]
    {
        // PawShell's compositor under us, else nothing that can be asked.
        #[cfg(unix)]
        if let Some(client) = paw_wayland::client() {
            return Arc::new(wayland::Wayland::new(client.clone()));
        }
        none()
    }
}

/// The X display `name` names (`$DISPLAY` when None), with our server in
/// front of it (experimental): its size and pointer, our windows on it.
#[cfg(unix)]
pub fn x11_display(name: Option<&str>) -> anyhow::Result<Arc<dyn Native>> {
    x11::X11Display::connect(name)
}

/// No native windows (another's Wayland compositor, macOS): one empty screen.
pub fn none() -> Arc<dyn Native> {
    Arc::new(NoWindows)
}

struct NoWindows;

impl Native for NoWindows {
    fn screen(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        (0, 0)
    }
    fn capture(&self, _window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        Some(vec![0; rect.w as usize * rect.h as usize * 4])
    }
    fn act(&self, _id: u64, _action: Action) {}
}
