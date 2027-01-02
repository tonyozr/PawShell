//! The thin seam between the GPUI UI and the host system. Everything
//! OS-specific the UI needs goes through here.

use std::path::{Path, PathBuf};

use gpui::Window;
use paw_core::config::PinnedApp;
use paw_core::{AppId, IconData};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellRole {
    Desktop,
    Dock,
    Menu,
    /// A notification banner: topmost, never activated.
    Banner,
}

/// An ordinary window of the shell's own (Settings): the dock lists it
/// like an app's. (X11 lists every ordinary window already.)
pub fn mark_app_window(handle: NativeHandle) {
    #[cfg(windows)]
    if let NativeHandle::Win32(hwnd) = handle {
        paw_win32::shell_role::mark_app_window(hwnd);
    }
    #[cfg(not(windows))]
    let _ = handle;
}

/// Gives one of our ordinary windows its own icon (GPUI gives every
/// window the executable's).
/// `scale`: the window's scale factor (Windows draws its icon in device px).
pub fn set_window_icon(handle: NativeHandle, scale: f32, icon: fn(u32) -> paw_core::IconData) {
    #[cfg(not(windows))]
    let _ = scale;
    match handle {
        // By its app id, the entry of that name.
        NativeHandle::Wayland(_) => {}
        #[cfg(windows)]
        NativeHandle::Win32(hwnd) => {
            let small = icon((16. * scale).round() as u32);
            // Big enough for the dock too (Windows scales it down for Alt+Tab).
            let big = icon((64. * scale).round().max(128.) as u32);
            paw_win32::set_window_icon(hwnd, &small, &big);
        }
        NativeHandle::X11(xid) => {
            if let Some(client) = x11_roles() {
                let sizes: Vec<_> = [16, 32, 48, 64, 128].map(icon).into();
                let icons: Vec<_> = sizes
                    .iter()
                    .map(|i| (i.width, i.height, i.bgra.as_slice()))
                    .collect();
                if let Err(err) = client.set_icon(xid, &icons) {
                    log::warn!("X11: window icon: {err:#}");
                }
            }
        }
        _ => {}
    }
}

/// Native handle of one of our own GPUI windows.
#[derive(Clone, Copy, Debug)]
pub enum NativeHandle {
    #[cfg_attr(not(windows), allow(dead_code))]
    Win32(isize),
    X11(u32),
    /// Its `wl_surface`'s number, on our own compositor.
    #[cfg_attr(windows, allow(dead_code))]
    Wayland(u32),
    Unknown,
}

pub fn native_handle(window: &Window) -> NativeHandle {
    #[cfg(unix)]
    if wayland().is_some()
        && let Some(id) = paw_wayland::surface_id(window)
    {
        return NativeHandle::Wayland(id);
    }
    // `Window` has an inherent `window_handle()` too; we want the raw one.
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => NativeHandle::Win32(h.hwnd.get()),
        Ok(RawWindowHandle::Xcb(h)) => NativeHandle::X11(h.window.get()),
        // Window is c_ulong: u32 on Windows, u64 on Unix.
        #[allow(clippy::unnecessary_cast)]
        Ok(RawWindowHandle::Xlib(h)) => NativeHandle::X11(h.window as u32),
        _ => NativeHandle::Unknown,
    }
}

pub fn apply_role(handle: NativeHandle, role: ShellRole) {
    #[cfg(windows)]
    if let NativeHandle::Win32(hwnd) = handle {
        paw_win32::shell_role::ensure_shown(hwnd);
    }
    match handle {
        #[cfg(windows)]
        NativeHandle::Win32(hwnd) => paw_win32::shell_role::apply(
            hwnd,
            match role {
                ShellRole::Desktop => paw_win32::shell_role::ShellRole::Desktop,
                ShellRole::Dock => paw_win32::shell_role::ShellRole::Dock,
                ShellRole::Menu => paw_win32::shell_role::ShellRole::Menu,
                ShellRole::Banner => paw_win32::shell_role::ShellRole::Banner,
            },
        ),
        NativeHandle::X11(xid) => {
            if let Some(client) = x11_roles() {
                let role = match role {
                    ShellRole::Desktop => paw_x11::roles::ShellRole::Desktop,
                    ShellRole::Dock => paw_x11::roles::ShellRole::Dock,
                    // GPUI pop-ups are already override-redirect on X11,
                    // and those that ask for focus (menus, panels) grab the
                    // keyboard, so the window that has the focus keeps it.
                    ShellRole::Menu | ShellRole::Banner => return,
                };
                if let Err(err) = client.apply(xid, role) {
                    log::warn!("X11: cannot apply {role:?} role: {err:#}");
                }
            }
        }
        // Opened as what it is ([`panel`]).
        NativeHandle::Wayland(_) => {}
        _ => log::warn!("no way to apply {role:?} role to {handle:?}"),
    }
}

/// Places one of our windows so its content covers exactly the given screen
/// rectangle (physical px), with mouse input limited to a rounded rectangle.
pub fn set_frame(handle: NativeHandle, x: i32, y: i32, w: i32, h: i32, radius: i32) {
    match handle {
        #[cfg(windows)]
        NativeHandle::Win32(hwnd) => {
            paw_win32::shell_role::set_client_frame(hwnd, x, y, w, h, radius)
        }
        NativeHandle::X11(xid) => {
            if let Some(client) = x11_roles() {
                let _ = client.configure(xid, x, y, w.max(1) as u32, h.max(1) as u32);
            }
        }
        #[cfg(unix)]
        NativeHandle::Wayland(id) => {
            if let Some(client) = wayland() {
                client.place(id, wayland_rect((x, y, w.max(1), h.max(1))));
            }
        }
        _ => {}
    }
    let _ = radius;
}

/// Makes a desktop window cover its monitor exactly.
pub fn fill_monitor(handle: NativeHandle, frame: Frame) {
    match handle {
        #[cfg(windows)]
        NativeHandle::Win32(hwnd) => paw_win32::shell_role::fill_monitor(hwnd, frame),
        _ => set_frame(handle, frame.0, frame.1, frame.2, frame.3, 0),
    }
}

/// x, y, width and height in physical px of the whole screen.
pub type Frame = (i32, i32, i32, i32);

/// A monitor as the platform has it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Monitor {
    pub id: u64,
    pub rect: Frame,
    pub primary: bool,
    /// GPUI's display it is on, and that one's size: on X11 all are on one.
    pub display: u64,
    pub whole: Frame,
}

/// The monitors; none if the platform does not say. Asked for at every
/// frame drawn, so what was found is good for a moment.
pub fn monitors() -> Vec<Monitor> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static KNOWN: Mutex<Option<(Instant, Vec<Monitor>)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((since, all)) = &*known
        && since.elapsed() < Duration::from_millis(250)
    {
        return all.clone();
    }
    let all = read_monitors();
    *known = Some((Instant::now(), all.clone()));
    all
}

#[cfg(windows)]
fn read_monitors() -> Vec<Monitor> {
    let frame =
        |r: windows::Win32::Foundation::RECT| (r.left, r.top, r.right - r.left, r.bottom - r.top);
    let all = paw_win32::system::monitors().into_iter();
    all.map(|m| {
        let half = m.rect != m.whole && !m.primary;
        Monitor {
            id: m.handle + u64::from(half),
            rect: frame(m.rect),
            primary: m.primary,
            display: m.handle,
            whole: frame(m.whole),
        }
    })
    .collect()
}

/// Our own compositor, when it is the platform.
#[cfg(unix)]
fn wayland() -> Option<&'static std::sync::Arc<paw_wayland::Client>> {
    paw_wayland::client()
}

/// How many of our physical pixels there are to one of the screen's
/// coordinates, where the platform says it: Wayland's are logical, the same
/// across displays, and so the physical ones are made from one scale.
pub fn screen_scale() -> Option<f32> {
    #[cfg(unix)]
    if let Some(client) = wayland() {
        let state = client.state();
        return Some(state.outputs.first().map_or(1., |o| o.scale as f32));
    }
    None
}

#[cfg(unix)]
fn wayland_rect((x, y, w, h): Frame) -> paw_wayland::ipc::Rect {
    let scale = screen_scale().unwrap_or(1.);
    let to = |v: i32| (v as f32 / scale).round() as i32;
    paw_wayland::ipc::Rect::new(to(x), to(y), to(w), to(h))
}

#[cfg(unix)]
fn from_wayland(r: paw_wayland::ipc::Rect) -> Frame {
    let scale = screen_scale().unwrap_or(1.);
    let to = |v: i32| (v as f32 * scale).round() as i32;
    (to(r.x), to(r.y), to(r.w), to(r.h))
}

/// What a monitor's [`Monitor::display`] is of GPUI's display.
pub fn display_number(display: &dyn gpui::PlatformDisplay) -> u64 {
    #[cfg(unix)]
    if wayland().is_some() {
        return display.uuid().map_or(0, |id| id.as_u64_pair().1);
    }
    display.id().into()
}

/// See [`crate::screens::Screen::panel`]; `at` is from the display's corner.
pub fn panel(role: ShellRole, at: gpui::Point<gpui::Pixels>) -> gpui::WindowKind {
    #[cfg(unix)]
    if wayland().is_some() {
        use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
        let none = gpui::px(0.);
        return gpui::WindowKind::LayerShell(LayerShellOptions {
            namespace: format!("pawshell-{role:?}").to_lowercase(),
            layer: match role {
                ShellRole::Desktop => Layer::Background,
                ShellRole::Dock => Layer::Top,
                ShellRole::Menu | ShellRole::Banner => Layer::Overlay,
            },
            anchor: Anchor::TOP | Anchor::LEFT,
            margin: Some((at.y, none, none, at.x)),
            keyboard_interactivity: match role {
                // Till a click elsewhere: by that it knows to close.
                ShellRole::Menu => KeyboardInteractivity::OnDemand,
                _ => KeyboardInteractivity::None,
            },
            ..Default::default()
        });
    }
    let _ = (role, at);
    gpui::WindowKind::PopUp
}

#[cfg(not(windows))]
fn read_monitors() -> Vec<Monitor> {
    if let Some(client) = wayland() {
        let state = client.state();
        let outputs = state.outputs.iter();
        return outputs
            .map(|o| Monitor {
                id: o.id.into(),
                rect: from_wayland(o.rect),
                primary: o.primary,
                display: uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, o.name.as_bytes())
                    .as_u64_pair()
                    .1,
                whole: from_wayland(o.rect),
            })
            .collect();
    }
    let Some((all, (w, h))) = x11_roles().and_then(|client| client.monitors()) else {
        return Vec::new();
    };
    let all = all.into_iter();
    all.map(|(name, rect, primary)| Monitor {
        id: name.into(),
        rect,
        primary,
        display: 0,
        whole: (0, 0, w, h),
    })
    .collect()
}

/// The monitor an app's window is on, by its middle.
pub fn monitor_with(window: paw_core::WindowId) -> Option<u64> {
    #[cfg(windows)]
    let middle = (window.backend == paw_core::BackendKind::Win32)
        .then(|| paw_win32::system::window_middle(window.raw))??;
    #[cfg(not(windows))]
    let middle = match wayland() {
        Some(client) => {
            let (x, y, w, h) = from_wayland(client.state().window(window.raw)?.rect);
            (x + w / 2, y + h / 2)
        }
        None => x11_roles()?.window_middle(window.raw as u32)?,
    };
    crate::screens::under(middle)
}

/// Limits where a shell window is hit and drawn: a rounded rectangle in
/// its client area (physical px), or all of it for `None`. `visible` is
/// what shows of it on X11 without a compositor (transparent pixels come
/// out black there): the dock's pill, even while all of it takes clicks.
pub fn set_shape(
    handle: NativeHandle,
    shape: Option<(i32, i32, i32, i32, i32)>,
    visible: Option<(i32, i32, i32, i32, i32)>,
) {
    match handle {
        #[cfg(windows)]
        NativeHandle::Win32(hwnd) => paw_win32::shell_role::set_client_shape(hwnd, shape),
        NativeHandle::X11(xid) => {
            if let Some(client) = x11_roles()
                && let Err(err) = client.set_shape(xid, shape, visible)
            {
                log::warn!("X11: cannot shape the window: {err:#}");
            }
        }
        #[cfg(unix)]
        NativeHandle::Wayland(id) => {
            if let Some(client) = wayland() {
                let shape = shape.map(|(x, y, w, h, _)| vec![wayland_rect((x, y, w, h))]);
                client.surface(id, paw_wayland::ipc::SurfaceOp::Shape(shape));
            }
        }
        _ => {
            let _ = (shape, visible);
        }
    }
}

/// Whether the compositor blurs what is under our menus and panels.
pub fn live_glass() -> bool {
    #[cfg(unix)]
    let live = wayland().is_some_and(|client| client.state().glass);
    #[cfg(not(unix))]
    let live = false;
    live
}

/// The dock's glass: live blur under its pill (Windows, and our Wayland
/// compositor; elsewhere, or when it cannot be made, the dock is a plain
/// tinted pane).
#[cfg_attr(not(windows), allow(dead_code))]
pub struct DockGlass {
    #[cfg(unix)]
    surface: u32,
    #[cfg(unix)]
    scale: f32,
    /// As last told: the dock is drawn more often than it moves.
    #[cfg(unix)]
    told: std::cell::Cell<Option<paw_wayland::ipc::Glass>>,
    #[cfg(windows)]
    glass: paw_win32::glass::Glass,
}

/// Where the glass is in the dock's window, physical px.
#[derive(Clone, Copy)]
pub struct GlassPane {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    pub opacity: f32,
}

impl DockGlass {
    pub fn new(handle: NativeHandle, scale: f32) -> Option<Self> {
        match handle {
            #[cfg(windows)]
            NativeHandle::Win32(hwnd) => paw_win32::glass::Glass::new(hwnd, scale)
                .inspect_err(|err| log::warn!("no glass under the dock: {err}"))
                .ok()
                .map(|glass| Self { glass }),
            #[cfg(unix)]
            NativeHandle::Wayland(surface) if live_glass() => Some(Self {
                surface,
                scale,
                told: Default::default(),
            }),
            _ => {
                let _ = scale;
                None
            }
        }
    }

    pub fn set_frame(&self, (x, y, w, h): (i32, i32, i32, i32)) {
        #[cfg(windows)]
        self.glass.set_frame(x, y, w, h);
        #[cfg(not(windows))]
        let _ = (x, y, w, h);
    }

    /// Keeps it right below the dock.
    pub fn restack(&self) {
        #[cfg(windows)]
        self.glass.restack();
    }

    pub fn set_pane(&self, pane: Option<GlassPane>) {
        #[cfg(windows)]
        if let Err(err) = self.glass.set_pane(pane.map(|p| paw_win32::glass::Pane {
            x: p.x,
            y: p.y,
            width: p.width,
            height: p.height,
            radius: p.radius,
            opacity: p.opacity,
        })) {
            log::warn!("cannot lay out the dock's glass: {err}");
        }
        #[cfg(unix)]
        if let Some(client) = wayland() {
            let glass = pane.map(|p| paw_wayland::ipc::Glass {
                x: p.x / self.scale,
                y: p.y / self.scale,
                w: p.width / self.scale,
                h: p.height / self.scale,
                radius: p.radius / self.scale,
                opacity: p.opacity,
            });
            if self.told.replace(glass) != glass {
                client.surface(self.surface, paw_wayland::ipc::SurfaceOp::Glass(glass));
            }
        }
    }
}

#[cfg(unix)]
impl Drop for DockGlass {
    fn drop(&mut self) {
        self.set_pane(None);
    }
}

fn x11_roles() -> Option<&'static paw_x11::roles::RoleClient> {
    static CLIENT: std::sync::OnceLock<Option<paw_x11::roles::RoleClient>> =
        std::sync::OnceLock::new();
    // The display there is then is our own server's: nothing to ask it.
    #[cfg(unix)]
    if wayland().is_some() {
        return None;
    }
    CLIENT
        .get_or_init(|| {
            paw_x11::roles::RoleClient::connect(None)
                .inspect_err(|err| log::warn!("X11 role client: {err:#}"))
                .ok()
        })
        .as_ref()
}

/// How running windows are matched to a pinned app: by full id, or by the
/// executable's file name (catches redirections such as System32 notepad
/// launching the Store Notepad).
#[derive(Clone, Debug)]
pub struct PinMatch {
    pub app: AppId,
    pub exe_name: Option<String>,
    /// Its program, where it can be told running without windows.
    pub program: Option<PathBuf>,
}

/// Pinned programs that an update has moved: their pins follow.
pub fn follow_updates(pins: &mut [PinnedApp]) {
    #[cfg(windows)]
    for pin in pins {
        if let Some(now) = paw_win32::apps::moved_program(Path::new(&pin.command)) {
            pin.command = now.to_string_lossy().into_owned();
        }
    }
    #[cfg(not(windows))]
    let _ = pins;
}

/// Whether `app` is the system's file manager, which the dock puts first,
/// before the Apps button (the Finder's place): Explorer on Windows, the
/// default app for folders (`inode/directory`) on freedesktop systems.
pub fn is_file_manager(app: &AppId) -> bool {
    #[cfg(windows)]
    {
        app.0.ends_with("\\explorer.exe")
    }
    #[cfg(not(windows))]
    {
        static FILE_MANAGER: std::sync::OnceLock<Option<AppId>> = std::sync::OnceLock::new();
        FILE_MANAGER
            .get_or_init(|| {
                paw_freedesktop::apps::default_for("inode/directory")
                    .map(|entry| AppId::x11_class(&entry.window_class()))
            })
            .as_ref()
            == Some(app)
    }
}

/// The desktop entry of an X11 app (by the class its id stands for, or
/// the program), to start it as its entry says: with the entry's command,
/// not the program found running (Fedora's Firefox runs through a script).
pub fn x11_app_entry(app: &AppId, exe: Option<&Path>) -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        let class = app.0.strip_prefix("x11:")?;
        paw_freedesktop::apps::for_window(class, exe).map(|entry| entry.path)
    }
    #[cfg(windows)]
    {
        let _ = (app, exe);
        None
    }
}

pub fn pin_match(pin: &PinnedApp) -> PinMatch {
    // A widget: no window is it.
    if let Some(id) = &pin.widget {
        return PinMatch {
            app: AppId(format!("widget:{id}")),
            exe_name: None,
            program: None,
        };
    }
    if let Some(id) = &pin.app_id {
        // Pinned from a window: the app its class stands for, as the
        // window's own id is found (pins made before that kept the class).
        #[cfg(not(windows))]
        if let Some(class) = id.strip_prefix("x11:")
            && let Some(entry) =
                paw_freedesktop::apps::for_window(class, executable_path(&pin.command).as_deref())
        {
            return PinMatch {
                app: AppId::x11_class(&entry.window_class()),
                exe_name: None,
                program: None,
            };
        }
        return PinMatch {
            app: AppId(id.clone()),
            exe_name: None,
            program: None,
        };
    }
    #[cfg(windows)]
    {
        // An app from the Apps window: started by its shell id or shortcut,
        // matched by the executable behind it (found again each time: Store
        // apps move to a new folder with every update).
        let shortcut = Path::new(&pin.command)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        let resolved = if shortcut || is_shell_target(&pin.command) {
            paw_win32::apps::executable_of(Path::new(&pin.command))
        } else {
            paw_win32::system::resolve_executable(&pin.command)
        };
        let path = resolved.unwrap_or_else(|| PathBuf::from(&pin.command));
        let exe_name = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
        // A program that only starts the app's own.
        let path = paw_win32::programs::started_by(&path).unwrap_or(path);
        PinMatch {
            // By the id its windows give, where several apps start with one
            // program; by that program's name still, if they give none.
            app: match paw_win32::apps::hosted_id(Path::new(&pin.command)) {
                Some(id) => AppId::win32_app(id),
                None => AppId::win32_exe(&path.to_string_lossy()),
            },
            exe_name,
            program: paw_win32::programs::tells(&path).then_some(path),
        }
    }
    #[cfg(not(windows))]
    {
        // A desktop entry (or the program of one): its windows' class.
        if let Some(entry) = paw_freedesktop::apps::for_command(&pin.command) {
            return PinMatch {
                app: AppId::x11_class(&entry.window_class()),
                exe_name: entry.program().map(|p| p.to_lowercase()),
                program: None,
            };
        }
        let name = Path::new(&pin.command)
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        PinMatch {
            app: AppId::x11_class(&name),
            exe_name: Some(name),
            program: None,
        }
    }
}

/// Which of these programs run, windows or not, by their place in the list.
/// A process counts for the first it fits. Not for the UI thread.
pub fn running_programs(programs: &[PathBuf]) -> Vec<usize> {
    #[cfg(windows)]
    return paw_win32::programs::running(programs);
    #[cfg(not(windows))]
    {
        let _ = programs;
        Vec::new()
    }
}

/// Quits a program that runs without windows: asked to, ended if it stays;
/// `force`: ended at once.
pub fn quit_program(program: PathBuf, force: bool) {
    #[cfg(windows)]
    run_detached("paw-quit", move || {
        paw_win32::programs::quit(&program, force)
    });
    #[cfg(not(windows))]
    let _ = (program, force);
}

/// Is Alt held right now (for menus opened while it is)?
pub fn alt_held() -> bool {
    #[cfg(windows)]
    return paw_win32::session::alt_held();
    #[cfg(not(windows))]
    false
}

/// How the shell names a program in its lists: its file name, lowercase.
pub fn program_name(exe: &Path) -> String {
    exe.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// Whether a program starts at sign-in, the system's way. `None` where
/// the shell does not manage that (not Windows).
pub fn opens_at_login(exe: &Path) -> Option<bool> {
    #[cfg(windows)]
    return Some(paw_win32::startup::opens_at_login(exe));
    #[cfg(not(windows))]
    {
        let _ = exe;
        None
    }
}

/// Sets a program to start at sign-in or not, the system's way.
pub fn set_opens_at_login(exe: &Path, args: &[String], name: &str, on: bool) -> anyhow::Result<()> {
    #[cfg(windows)]
    return paw_win32::startup::set_opens_at_login(exe, args, name, on);
    #[cfg(not(windows))]
    {
        let _ = (exe, args, name, on);
        anyhow::bail!("not on this system")
    }
}

/// The icon file a window names for its app, when that app runs inside
/// another's program (whose icon would be wrong).
pub fn hosted_app_icon(window: u64) -> Option<PathBuf> {
    #[cfg(windows)]
    return paw_win32::system::hosted_app(window)?.icon;
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// Arguments to pin a running window's program with (`mintty -`).
pub fn relaunch_args(window: u64, exe: &Path) -> Vec<String> {
    #[cfg(windows)]
    return paw_win32::system::relaunch_args(window, exe);
    #[cfg(not(windows))]
    {
        let _ = (window, exe);
        Vec::new()
    }
}

/// A shell target such as `shell:AppsFolder\<id>` rather than a program.
pub fn is_shell_target(command: &str) -> bool {
    command
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

pub fn launch(command: &str, args: &[String]) {
    drop(launch_result(command, args));
}

fn launch_result(
    command: &str,
    args: &[String],
) -> futures::channel::oneshot::Receiver<anyhow::Result<()>> {
    let (tx, rx) = futures::channel::oneshot::channel();
    let command = command.to_string();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut args = args.to_vec();
    // `explorer.exe` with no arguments, while Explorer is not the shell,
    // starts the whole Explorer shell (startup programs included) or the
    // configured shell, which is us. With a folder it only opens a window.
    #[cfg(windows)]
    if args.is_empty()
        && std::path::Path::new(&command)
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
    {
        // Quick access ("Home" on Windows 11).
        args.push("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}".into());
    }
    // Off the UI thread: ShellExecute runs a nested message loop (COM, DDE)
    // that would run GPUI callbacks in the middle of the click handler
    // that called us, and GPUI panics on that re-entrancy.
    let spawned = std::thread::Builder::new()
        .name("paw-launch".into())
        .spawn(move || {
            #[cfg(windows)]
            let result = paw_win32::system::launch(&command, &args);
            #[cfg(not(windows))]
            let result = match command
                .ends_with(".desktop")
                .then(|| paw_freedesktop::apps::for_command(&command))
                .flatten()
            {
                Some(entry) => paw_freedesktop::apps::launch(&entry, &args),
                None => paw_freedesktop::spawn(paw_core::launch::app_env(
                    std::process::Command::new(&command).args(&args),
                ))
                .map_err(anyhow::Error::from),
            };
            if let Err(err) = &result {
                log::error!("cannot start {command}: {err:#}");
            }
            let _ = tx.send(result);
        });
    if let Err(err) = spawned {
        log::error!("launch thread: {err}");
    }
    rx
}

/// Starts a program the shell keeps running (a widget, a Control Center
/// tray app), not one the user opens. On Windows it has no console
/// window and ends when the shell does, however that ends: quit, restart,
/// crash, ended by the system. Else each run of the shell would leave
/// its programs beside the ones the next run starts.
pub fn start_kept(command: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command.spawn()?;
    #[cfg(windows)]
    if let Err(err) = paw_win32::end_with_us(&child) {
        log::warn!(
            "{} may outlive the shell: {err}",
            command.get_program().to_string_lossy()
        );
    }
    Ok(child)
}

/// Opens a file, folder or shell target with its default handler.
pub fn open_path(path: &Path) {
    drop(open_path_result(path));
}

pub fn open_path_result(path: &Path) -> futures::channel::oneshot::Receiver<anyhow::Result<()>> {
    #[cfg(not(windows))]
    if !path.extension().is_some_and(|e| e == "desktop") {
        return launch_result("xdg-open", &[path.to_string_lossy().into_owned()]);
    }
    launch_result(&path.to_string_lossy(), &[])
}

/// Icon for an executable or file that is not running (pinned apps).
pub fn file_icon(path: &Path, size: u32) -> Option<IconData> {
    #[cfg(windows)]
    {
        paw_win32::file_icon(path, size)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let meta = std::fs::metadata(path).ok();
        // An app: its desktop entry's icon.
        let program = meta
            .as_ref()
            .is_some_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
        if ext == "desktop" || program {
            let icon = paw_freedesktop::apps::for_command(&path.to_string_lossy())?.icon?;
            return paw_freedesktop::icons::load(&[&icon], size);
        }
        // A small picture (an icon given in the config, an image in a
        // folder's list) shows itself; other files their type's icon.
        let small = meta.as_ref().is_some_and(|m| m.len() < 512 * 1024);
        if small
            && matches!(ext.as_str(), "png" | "svg" | "jpg" | "jpeg" | "webp")
            && let Some(icon) = paw_freedesktop::icons::render(path, size)
        {
            return Some(icon);
        }
        paw_freedesktop::icons::for_file(path, size)
    }
}

/// The name of the app a program is, where it is known.
pub fn known_app_name(program: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        Some(paw_win32::app_display_name(program))
    }
    #[cfg(not(windows))]
    {
        let entry = paw_freedesktop::apps::for_command(&program.to_string_lossy())?;
        Some(entry.name).filter(|n| !n.is_empty())
    }
}

/// The program a process runs.
pub fn program_of(pid: u32) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        paw_win32::process_image_path(pid)
    }
    #[cfg(not(windows))]
    {
        paw_x11::process::program(pid)
    }
}

/// Follows who looks at the screen or acts for the user, as the platform
/// tells ([`crate::monitor`]).
pub fn watch_activity() {
    #[cfg(windows)]
    paw_win32::activity::start();
    #[cfg(not(windows))]
    paw_freedesktop::watch::start();
}

/// The app the desktop portal shares the screen with.
pub fn screen_sharer() -> Option<paw_core::activity::Party> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::watch::sharer()
    }
}

/// The installed app's own icon for a window, where the platform keeps a
/// list of apps with icons (freedesktop desktop entries). Windows: the
/// window's icon is that already.
pub fn app_icon(info: &paw_core::WindowInfo, size: u32) -> Option<IconData> {
    #[cfg(not(windows))]
    {
        let class = info.app.0.strip_prefix("x11:").unwrap_or(&info.app.0);
        let entry = paw_freedesktop::apps::for_window(class, info.exe_path.as_deref())?;
        paw_freedesktop::icons::load(&[entry.icon.as_deref()?], size)
    }
    #[cfg(windows)]
    {
        let _ = (info, size);
        None
    }
}

/// Names Wayland windows' apps, likewise.
#[cfg(unix)]
pub fn wayland_namer() -> paw_wayland::backend::AppNamer {
    let namer = app_namer();
    Box::new(move |id, exe| {
        let named = namer.as_ref()?(id, exe)?;
        Some((named.name, named.class))
    })
}

/// Reads the global menus of X11 apps (freedesktop: over D-Bus).
pub fn app_menus() -> Option<std::sync::Arc<dyn paw_x11::appmenu::AppMenus>> {
    #[cfg(not(windows))]
    {
        paw_freedesktop::appmenu::start()
            .map(|m| m as std::sync::Arc<dyn paw_x11::appmenu::AppMenus>)
    }
    #[cfg(windows)]
    {
        None
    }
}

/// Names X11 windows' apps as the platform knows them (freedesktop: the
/// desktop entry's `Name`).
pub fn app_namer() -> Option<paw_x11::AppNamer> {
    #[cfg(not(windows))]
    {
        Some(Box::new(|class, exe| {
            let entry = paw_freedesktop::apps::for_window(class, exe)?;
            Some(paw_x11::NamedApp {
                name: if entry.name.is_empty() {
                    class.to_string()
                } else {
                    entry.name.clone()
                },
                class: entry.window_class(),
            })
        }))
    }
    #[cfg(windows)]
    {
        None
    }
}

pub fn executable_path(command: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        paw_win32::system::resolve_executable(command)
    }
    #[cfg(not(windows))]
    {
        let path = Path::new(command);
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(command))
                .find(|p| p.is_file())
        })
    }
}

/// The background the platform is set to show, on `monitor` (a display id
/// from [`monitor_of`]) or in common.
pub fn system_wallpaper(monitor: Option<&str>) -> paw_core::Wallpaper {
    #[cfg(windows)]
    {
        paw_win32::wallpaper::current_for(monitor)
    }
    #[cfg(not(windows))]
    {
        let _ = monitor;
        paw_freedesktop::home::wallpaper()
    }
}

/// Tells the platform what the desktops show, for what it makes of it
/// itself: Windows' Mica. `of` gives the background of a display and its
/// picture made small, or nothing to keep it from the platform.
pub fn share_wallpapers(
    of: impl Fn(
        &str,
    ) -> Option<(
        paw_core::Wallpaper,
        Option<std::sync::Arc<paw_core::ReducedPicture>>,
    )>,
) {
    #[cfg(windows)]
    paw_win32::mica::show(
        paw_win32::wallpaper::monitors()
            .into_iter()
            .filter_map(|(id, rect)| {
                let (wallpaper, picture) = of(&id)?;
                Some(paw_win32::mica::Display {
                    rect,
                    wallpaper,
                    picture,
                })
            })
            .collect(),
    );
    #[cfg(not(windows))]
    let _ = of;
}

/// The name of a monitor ([`Monitor::id`]), the same after a restart, if
/// the platform has such.
pub fn monitor_name(id: u64) -> Option<String> {
    #[cfg(windows)]
    return paw_win32::wallpaper::name_of(id);
    #[cfg(not(windows))]
    {
        let _ = id;
        None
    }
}

/// The family of the platform's interface font, when GPUI's own
/// `.SystemUIFont` would not find it: on Linux GPUI takes it for IBM Plex
/// Sans, which Zed ships and the system usually lacks.
pub fn ui_font_family() -> Option<String> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::home::ui_font()
    }
}

/// The platform's look: light or dark, accent colour...
pub fn system_appearance() -> paw_core::Appearance {
    #[cfg(windows)]
    {
        paw_win32::appearance::current_appearance()
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::home::appearance()
    }
}

/// The XSETTINGS manager of PawShell's X11 session (freedesktop): X apps,
/// GTK above all, are told the look the shell follows.
#[cfg(not(windows))]
static XSETTINGS: std::sync::OnceLock<Option<paw_x11::xsettings::Manager>> =
    std::sync::OnceLock::new();

/// Takes XSETTINGS as `mode` says (`x11.xsettings`) and publishes the look.
/// On Windows, PawShell's own X server tells its clients (`paw-xserver`).
pub fn start_xsettings(display: Option<&str>, mode: paw_core::config::Toggle) {
    #[cfg(windows)]
    let _ = (display, mode);
    #[cfg(not(windows))]
    {
        use paw_core::config::Toggle;
        use paw_x11::xsettings::{Manager, Takeover};
        let takeover = match mode {
            Toggle::Off => return,
            Toggle::Auto => Takeover::IfFree,
            Toggle::On => Takeover::Always,
        };
        let manager = Manager::start(display, takeover, &x_look())
            .inspect_err(|err| log::warn!("XSETTINGS: {err:#}"))
            .ok()
            .flatten();
        let _ = XSETTINGS.set(manager);
    }
}

/// Publishes the look again (it changed), when PawShell manages XSETTINGS.
/// On Windows, PawShell's own X server tells its clients (`paw-xserver`).
pub fn publish_xsettings() {
    #[cfg(not(windows))]
    if let Some(Some(manager)) = XSETTINGS.get() {
        manager.publish(&x_look());
    }
    tell_x_server_appearance();
}

/// Our own X server's clients hear the shell's appearance. On Windows the
/// server reads the system's itself; elsewhere it comes from the desktop's
/// settings (the portal), which the X display's XSETTINGS manager (GNOME's
/// own) may not repeat.
pub fn tell_x_server_appearance() {
    #[cfg(not(windows))]
    if let Some(server) = crate::xtray::server() {
        server.set_appearance(system_appearance());
    }
}

/// What X apps are told: what is known of the look, nothing made up (a
/// value left out, GTK takes its own).
#[cfg(not(windows))]
fn x_look() -> paw_x11::xsettings::Look {
    paw_x11::xsettings::Look {
        appearance: system_appearance(),
        ..Default::default()
    }
}

/// Reports `AppearanceChanged` whenever the platform's background or look
/// changes.
pub fn watch_appearance(events: paw_core::EventSender) {
    #[cfg(windows)]
    paw_win32::appearance::watch(move |_, _| {
        let _ = events.try_send(paw_core::ShellEvent::AppearanceChanged);
    });
    #[cfg(not(windows))]
    paw_freedesktop::home::watch(move || {
        let _ = events.try_send(paw_core::ShellEvent::AppearanceChanged);
    });
}

/// Whether the platform's Do Not Disturb / Focus Assist is on.
pub fn do_not_disturb() -> Option<bool> {
    #[cfg(windows)]
    {
        paw_win32::dnd::is_on()
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::dnd::is_on()
    }
}

/// Turns the platform's Do Not Disturb on or off (best effort).
pub fn set_do_not_disturb(on: bool) {
    run_detached("paw-dnd-set", move || {
        #[cfg(windows)]
        {
            let _ = paw_win32::dnd::set(on);
        }
        #[cfg(not(windows))]
        {
            paw_freedesktop::dnd::set(on);
        }
    });
}

/// Reports `DoNotDisturbChanged` whenever the platform's DND flips.
pub fn watch_do_not_disturb(events: paw_core::EventSender) {
    #[cfg(windows)]
    paw_win32::dnd::watch(move |on| {
        let _ = events.try_send(paw_core::ShellEvent::DoNotDisturbChanged(on));
    });
    #[cfg(not(windows))]
    paw_freedesktop::dnd::watch(move |on| {
        let _ = events.try_send(paw_core::ShellEvent::DoNotDisturbChanged(on));
    });
}

/// Keeps watching while alive; see [`watch_foreign_clicks`].
pub struct ClickWatch {
    #[cfg(windows)]
    _inner: paw_win32::click_watch::ClickWatch,
    #[cfg(not(windows))]
    _inner: ForeignClicks,
}

#[cfg(not(windows))]
#[allow(dead_code)]
enum ForeignClicks {
    X11(paw_x11::input::ClickWatch),
    #[cfg(unix)]
    Wayland(paw_wayland::ClickWatch),
}

/// Calls `callback` whenever a mouse button goes down over another
/// application's window, so menus can close on a click outside.
/// `callback` runs inside a system hook: it must only signal, not work.
pub fn watch_foreign_clicks(callback: impl Fn() + Send + Sync + 'static) -> Option<ClickWatch> {
    #[cfg(windows)]
    {
        paw_win32::click_watch::watch_foreign_clicks(callback).map(|w| ClickWatch { _inner: w })
    }
    #[cfg(not(windows))]
    {
        let watch = match wayland() {
            Some(client) => ForeignClicks::Wayland(client.watch_foreign_clicks(callback)),
            None => ForeignClicks::X11(paw_x11::input::watch_foreign_clicks(callback)?),
        };
        Some(ClickWatch { _inner: watch })
    }
}

/// True when another shell (Explorer) owns the desktop: we then run next to
/// it instead of replacing it.
pub fn companion_mode() -> bool {
    // Development: run next to another PawShell without taking its roles.
    if std::env::var_os("PAWSHELL_COMPANION").is_some() {
        return true;
    }
    #[cfg(windows)]
    {
        paw_win32::system::explorer_shell_running()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Where PawShell keeps its logs and state (`%LOCALAPPDATA%\\PawShell`).
#[cfg(windows)]
fn dirs_state() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| std::path::PathBuf::from(dir).join("PawShell"))
}

/// Becomes the shell; with `immersive`, also hosts Windows' immersive shell
/// (what UWP apps need to start).
pub fn enter_shell_mode(desktop: NativeHandle, immersive: bool) {
    #[cfg(windows)]
    if let NativeHandle::Win32(hwnd) = desktop {
        let is_shell = paw_win32::system::enter_shell_mode(hwnd);
        if is_shell {
            // Explorer's way for programs to set the background.
            paw_win32::wallpaper_service::start();
            // And for those that start others as the plain user.
            paw_win32::shell_windows::start(hwnd);
            paw_win32::mica::start();
        }
        if immersive
            && is_shell
            && let Some(dir) = dirs_state()
        {
            paw_win32::immersive::start(dir);
        }
    }
    let _ = (desktop, immersive);
}

/// The shell ends on its own (not by a crash).
pub fn exiting() {
    #[cfg(windows)]
    paw_win32::immersive::exiting();
}

/// When the Windows session ends, GPUI quits the app inside `WM_ENDSESSION`
/// and then calls `std::process::exit`, which hangs (see `exit`): Windows
/// said PawShell was keeping the computer from shutting down. So the
/// process is ended before that.
pub fn end_with_session(cx: &mut gpui::App) {
    #[cfg(windows)]
    cx.on_app_quit(|_| {
        if paw_win32::session::quitting_for_session_end() {
            log::info!("the Windows session ends");
            exit(paw_win32::session::SESSION_END_EXIT_CODE);
        }
        async {}
    })
    .detach();
    let _ = cx;
}

/// Ends the process with `code` (after `exiting`). Use it, not
/// `std::process::exit`: on Windows the hosted immersive shell's DLLs hang a
/// normal exit.
pub fn exit(code: i32) -> ! {
    #[cfg(windows)]
    {
        paw_win32::pointer::restore();
        paw_win32::detached_menu::restore_all();
        paw_win32::immersive::end_process(code);
    }
    #[cfg(not(windows))]
    std::process::exit(code)
}

/// The next start tries the immersive shell again, whatever crashes came
/// before.
pub fn retry_immersive() {
    #[cfg(windows)]
    if let Some(dir) = dirs_state() {
        paw_win32::immersive::forget_failures(&dir);
    }
}

pub fn tray_click(id: u64, kind: paw_core::TrayClick, window: &gpui::Window) {
    if crate::xtray::click(id, kind) {
        return;
    }
    #[cfg(windows)]
    paw_win32::tray::click(id, kind);
    #[cfg(unix)]
    if let Ok(window) = u32::try_from(id) {
        paw_x11::dockapps::tray::click(window, kind);
    } else {
        let at = window.bounds().origin + window.mouse_position();
        paw_freedesktop::tray::click(id, kind, (f32::from(at.x) as i32, f32::from(at.y) as i32));
    }
    let _ = (id, kind, window);
}

/// Laid over a tray icon, tells its app where on the screen it is.
pub fn tray_place(id: u64) -> impl gpui::IntoElement {
    use gpui::Styled as _;
    gpui::canvas(
        move |bounds, window, _| {
            #[cfg(windows)]
            if let NativeHandle::Win32(native) = native_handle(window) {
                let scale = window.scale_factor();
                let px = |v: gpui::Pixels| (f32::from(v) * scale).round() as i32;
                let rect = [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()];
                paw_win32::tray::set_place(id, native, rect.map(px));
            }
            let _ = (id, bounds, window);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Tells whether the menu asked of a tray icon is open. Menus we draw
/// ourselves are not its business (`menu::any_open`).
pub struct TrayMenuWatch {
    #[cfg(windows)]
    popups: paw_win32::popups::Popups,
}

impl TrayMenuWatch {
    /// To be called before the click that asks for the menu.
    pub fn before_click(id: u64) -> TrayMenuWatch {
        let _ = id;
        TrayMenuWatch {
            // Not a Windows icon: of our X server, whose windows are ours.
            #[cfg(windows)]
            popups: paw_win32::popups::Popups::before_menu_of(
                paw_win32::tray::owner_pid(id).unwrap_or_else(std::process::id),
            ),
        }
    }

    pub fn menu_open(&self) -> bool {
        #[cfg(windows)]
        {
            self.popups.menu_open()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

/// Quits the app behind a tray icon (closes it, ends it if it stays).
pub fn quit_tray_app(id: u64) {
    #[cfg(windows)]
    let _ = std::thread::Builder::new()
        .name("paw-tray-quit".into())
        .spawn(move || paw_win32::tray::quit_owner(id));
    let _ = id;
}

/// Short name of the current keyboard layout, if there are several to show.
pub fn keyboard_layout() -> Option<String> {
    #[cfg(windows)]
    {
        paw_win32::system::keyboard_layout()
    }
    #[cfg(not(windows))]
    {
        if let Some(client) = wayland() {
            let state = client.state();
            let layout = state.layouts.get(state.layout as usize)?;
            return (state.layouts.len() > 1).then(|| layout.to_uppercase());
        }
        x11_roles()?.keyboard_layout()
    }
}

pub fn next_keyboard_layout() {
    #[cfg(windows)]
    paw_win32::system::next_keyboard_layout();
    #[cfg(not(windows))]
    if let Some(client) = wayland() {
        client.tell(&paw_wayland::ipc::Request::NextLayout);
    } else if let Some(client) = x11_roles() {
        client.next_keyboard_layout();
    }
}

/// Opens the platform's on-screen keyboard.
pub fn show_virtual_keyboard() {
    #[cfg(windows)]
    // Not through `cmd /C start`: its console window came up for a moment,
    // and stage managers took it for a new app and put the others away.
    launch("osk.exe", &[]);
    #[cfg(not(windows))]
    {
        const KEYBOARDS: &[&str] = &[
            "onboard",
            "florence",
            "matchbox-keyboard",
            "squeekboard",
            "wvkbd-mobintl",
            "xvkbd",
        ];
        for name in KEYBOARDS {
            if paw_freedesktop::spawn(&mut std::process::Command::new(name)).is_ok() {
                return;
            }
        }
        log::warn!("no on-screen keyboard found");
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Power {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
}

pub fn power(action: Power) {
    #[cfg(windows)]
    {
        use paw_win32::session;
        let result = match action {
            // Takes until the computer is awake again.
            Power::Sleep => {
                run_detached("paw-sleep", || {
                    if let Err(err) = paw_win32::power::sleep() {
                        log::error!("sleep failed: {err:#}");
                    }
                });
                Ok(())
            }
            Power::Lock => session::lock(),
            Power::SignOut => session::sign_out(),
            Power::Restart => session::restart(),
            Power::ShutDown => session::shut_down(),
        };
        if let Err(err) = result {
            log::error!("{action:?} failed: {err:#}");
        }
    }
    #[cfg(not(windows))]
    run_detached("paw-power", move || {
        use paw_freedesktop::session;
        let result = match action {
            // The compositor's end is the session's.
            Power::SignOut if let Some(client) = wayland() => {
                client.ask(&paw_wayland::ipc::Request::Quit).map(|_| ())
            }
            Power::Lock if wayland().is_some() => session::lock_wayland(),
            Power::Lock => session::lock(),
            Power::Sleep => session::sleep(),
            Power::SignOut => session::sign_out(),
            Power::Restart => session::restart(),
            Power::ShutDown => session::shut_down(),
        };
        if let Err(err) = result {
            log::error!("{action:?} failed: {err:#}");
        }
    });
}

static CAN_SLEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Finds out whether the computer can sleep, for [`can_sleep`].
pub fn learn_sleep() {
    run_detached("paw-can-sleep", || {
        #[cfg(windows)]
        let can = paw_win32::power::can_sleep();
        #[cfg(not(windows))]
        let can = paw_freedesktop::session::can_sleep();
        let _ = CAN_SLEEP.set(can);
    });
}

pub fn can_sleep() -> bool {
    CAN_SLEEP.get().copied().unwrap_or(false)
}

/// Calls `changed` with the battery now and whenever it changes; `None`
/// without one.
pub fn watch_battery(changed: impl Fn(Option<paw_core::power::Battery>) + Send + 'static) {
    #[cfg(windows)]
    paw_win32::power::watch(changed);
    #[cfg(not(windows))]
    paw_freedesktop::power::watch(changed);
}

/// Is it on us to warn of an empty battery? Explorer and the desktops' power
/// managers do it themselves. Not for the UI thread.
pub fn warns_of_battery() -> bool {
    #[cfg(windows)]
    return !companion_mode();
    #[cfg(not(windows))]
    return !paw_freedesktop::power::manager_runs();
}

/// Opens the system's battery settings.
pub fn battery_settings() {
    #[cfg(windows)]
    launch("ms-settings:powersleep", &[]);
    #[cfg(not(windows))]
    launch_first(
        &[
            ("gnome-control-center", &["power"]),
            ("systemsettings", &["kcm_powerdevilprofilesconfig"]),
            ("xfce4-power-manager-settings", &[]),
            ("mate-power-preferences", &[]),
        ],
        "settings of the battery",
    );
}

/// How bright a monitor is, 0.0 – 1.0; `None` if it does not say. Slow: not
/// for the UI thread.
pub fn brightness(monitor: u64) -> Option<f32> {
    #[cfg(windows)]
    return paw_win32::brightness::get(monitor);
    #[cfg(not(windows))]
    {
        let _ = monitor;
        paw_freedesktop::brightness::get()
    }
}

/// Changes it off the UI thread; of a run of changes (a slider drag) the
/// last one counts.
pub fn set_brightness(monitor: u64, level: f32) {
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Mutex, OnceLock};
    static WORKER: OnceLock<Mutex<Sender<(u64, f32)>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<(u64, f32)>();
        run_detached("paw-brightness", move || {
            while let Ok(mut change) = rx.recv() {
                while let Ok(next) = rx.try_recv() {
                    change = next;
                }
                let (monitor, level) = change;
                #[cfg(windows)]
                let result = paw_win32::brightness::set(monitor, level);
                #[cfg(not(windows))]
                let result = {
                    let _ = monitor;
                    paw_freedesktop::brightness::set(level)
                };
                if let Err(err) = result {
                    log::warn!("changing the brightness: {err:#}");
                }
            }
        });
        Mutex::new(tx)
    });
    let worker = worker.lock().unwrap_or_else(|e| e.into_inner());
    let _ = worker.send((monitor, level));
}

/// The installed apps and what the system knows of them. Slow: not for the
/// UI thread, and so are the next ones.
pub fn installed_apps() -> paw_core::catalog::Installed {
    #[cfg(windows)]
    return paw_win32::usage::installed();
    #[cfg(not(windows))]
    paw_freedesktop::apps::installed()
}

/// Files that may match one of the queries, by the system's own search.
pub fn find_files(queries: &[String], limit: usize) -> Vec<PathBuf> {
    #[cfg(windows)]
    let mut found = paw_win32::usage::find_files(queries, limit);
    #[cfg(not(windows))]
    let mut found = paw_freedesktop::usage::find_files(queries, limit);
    // An index remembers deleted files for a while.
    found.retain(|f| f.exists());
    found
}

/// The program behind an entry of the Apps window that can be shown in its
/// folder (Store apps' folders are closed to the user).
pub fn program_of_app(target: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let store = paw_win32::apps::folder_id(target).is_some_and(|id| id.contains('!'));
        (!store)
            .then(|| paw_win32::apps::executable_of(target))
            .flatten()
    }
    #[cfg(not(windows))]
    Some(target.to_path_buf())
}

/// What to tell the properties of when nothing else is known of an app: its
/// program, a Store app's too, or the folder of one without a program (a
/// web app the browser made a package of).
pub fn file_of_app(target: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(program) = paw_win32::apps::executable_of(target) {
        return program;
    }
    #[cfg(windows)]
    if let Some(folder) = paw_win32::apps::package_folder(target) {
        return folder;
    }
    target.to_path_buf()
}

/// Opens the system's window about a file: what it is, where a shortcut
/// leads.
pub fn show_properties(path: PathBuf) {
    run_detached("paw-properties", move || {
        #[cfg(windows)]
        paw_win32::system::show_properties(&path);
        #[cfg(not(windows))]
        paw_freedesktop::apps::show_properties(&path);
    });
}

/// Whether [`launch_elevated`] works here.
pub const ELEVATES: bool = cfg!(windows);

/// Starts an app as administrator; the system asks the user first.
pub fn launch_elevated(target: &Path, args: &[String]) {
    #[cfg(windows)]
    {
        let args = args.to_vec();
        let target = target.to_string_lossy().into_owned();
        run_detached("paw-launch", move || {
            if let Err(err) = paw_win32::system::launch_elevated(&target, &args) {
                log::warn!("as administrator: {err:#}");
            }
        });
    }
    #[cfg(not(windows))]
    let _ = (target, args);
}

#[cfg(windows)]
pub use paw_win32::menu_extras::Link as AppTask;
/// Something an app offers to do from its icon.
#[cfg(not(windows))]
#[derive(Clone, Debug)]
pub struct AppTask {
    pub title: String,
}

/// What an app offers to do from its icon ("New Incognito window"), by a
/// window of it or what starts it. Slow: not for the UI thread.
pub fn app_tasks(window: Option<u64>, target: Option<&Path>) -> Vec<AppTask> {
    #[cfg(windows)]
    return paw_win32::menu_extras::tasks(window, target);
    #[cfg(not(windows))]
    {
        let _ = (window, target);
        Vec::new()
    }
}

pub fn run_app_task(task: AppTask) {
    #[cfg(windows)]
    run_detached("paw-task", move || paw_win32::menu_extras::run(&task));
    #[cfg(not(windows))]
    let _ = task;
}

/// Whether a window asks not to be kept in the dock.
pub fn prevents_pinning(window: paw_core::WindowId) -> bool {
    #[cfg(windows)]
    return window.backend == paw_core::BackendKind::Win32
        && paw_win32::system::prevents_pinning(window.raw);
    #[cfg(not(windows))]
    {
        let _ = window;
        false
    }
}

/// Uninstalls an app, or starts what does. Slow: not for the UI thread.
pub fn uninstall(removal: &paw_core::catalog::Removal) -> anyhow::Result<()> {
    #[cfg(windows)]
    return paw_win32::uninstall::uninstall(removal);
    #[cfg(not(windows))]
    anyhow::bail!("nothing uninstalls {} here", removal.name)
}

static SHORTCUTS_WORK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells `events` of the launcher key (Super tapped alone) and of the
/// shell's shortcuts, from now on. Ctrl+Shift+Esc opens the task manager,
/// as Explorer does on Windows.
pub fn watch_keyboard(events: async_channel::Sender<paw_core::shortcuts::Pressed>) -> bool {
    let tell = move |pressed| {
        let _ = events.try_send(pressed);
    };
    #[cfg(windows)]
    let works = {
        thread_local! {
            static WATCH: std::cell::RefCell<Option<paw_win32::win_key::WinKeyWatch>> =
                const { std::cell::RefCell::new(None) };
        }
        let watch = paw_win32::win_key::watch(tell);
        let works = watch.is_some();
        WATCH.with(|w| *w.borrow_mut() = watch);
        works
    };
    #[cfg(not(windows))]
    let works = if let Some(client) = wayland() {
        client.watch_shortcuts(tell.clone());
        let launcher = move || tell(paw_core::shortcuts::Pressed::Super);
        client.watch_keys(launcher, open_task_manager);
        true
    } else {
        paw_x11::input::watch_shortcuts(tell.clone());
        let launcher = move || tell(paw_core::shortcuts::Pressed::Super);
        paw_x11::input::watch_keys(launcher, open_task_manager)
    };
    SHORTCUTS_WORK.store(works, std::sync::atomic::Ordering::Relaxed);
    works
}

/// Whether the keyboard is watched: not next to Explorer.
pub fn shortcuts_work() -> bool {
    SHORTCUTS_WORK.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_shortcuts(config: &paw_core::shortcuts::ShortcutsConfig) {
    let keymap = paw_core::shortcuts::Keymap::new(config);
    #[cfg(windows)]
    paw_win32::win_key::set_keymap(keymap);
    #[cfg(not(windows))]
    match wayland() {
        Some(client) => client.set_keymap(keymap),
        None => paw_x11::input::set_keymap(keymap),
    }
}

/// While `on`, the next combination does nothing but reach Settings: on
/// Windows as `Pressed::Recorded`, on X11 its window gets the keys.
pub fn record_shortcut(on: bool) {
    if !shortcuts_work() {
        return;
    }
    #[cfg(windows)]
    paw_win32::win_key::record(on);
    #[cfg(not(windows))]
    match wayland() {
        Some(client) => client.suspend_shortcuts(on),
        None => paw_x11::input::suspend_shortcuts(on),
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Screenshot {
    Screen,
    /// Chosen with the mouse.
    Area,
    /// The program, with all its choices.
    Tool,
}

pub fn screenshot(what: Screenshot) {
    #[cfg(windows)]
    match what {
        Screenshot::Screen | Screenshot::Area => launch("ms-screenclip:", &[]),
        Screenshot::Tool => launch("snippingtool.exe", &[]),
    }
    #[cfg(not(windows))]
    {
        // Those programs see X11 screens only.
        if let Some(client) = wayland() {
            let shoot = move || shoot(client, what);
            let _ = std::thread::Builder::new()
                .name("paw-screenshot".into())
                .spawn(shoot);
            return;
        }
        let programs: &[(&str, &[&str])] = match what {
            Screenshot::Screen => &[
                ("spectacle", &["-f"]),
                ("gnome-screenshot", &[]),
                ("xfce4-screenshooter", &["-f"]),
                ("mate-screenshot", &[]),
                ("scrot", &[]),
            ],
            Screenshot::Area => &[
                ("spectacle", &["-r"]),
                ("gnome-screenshot", &["-a"]),
                ("xfce4-screenshooter", &["-r"]),
                ("mate-screenshot", &["-a"]),
                ("flameshot", &["gui"]),
                ("scrot", &["-s"]),
            ],
            Screenshot::Tool => &[
                ("spectacle", &[]),
                ("gnome-screenshot", &["-i"]),
                ("xfce4-screenshooter", &[]),
                ("mate-screenshot", &["-i"]),
                ("flameshot", &["launcher"]),
            ],
        };
        launch_first(programs, "screenshot program");
    }
}

/// A picture of our compositor's screen, into a file; an area is chosen with
/// `slurp`. Tells where it is.
#[cfg(not(windows))]
fn shoot(client: &paw_wayland::Client, what: Screenshot) {
    use paw_wayland::ipc::Rect;
    let tell = |title: &str, text: &str| {
        let mut tell = std::process::Command::new("notify-send");
        tell.args(["--app-name=PawShell", title, text]);
        if let Err(err) = paw_freedesktop::spawn(&mut tell) {
            log::warn!("{title}: {text} (notify-send: {err})");
        }
    };
    let mut note = "";
    let mut rect = client
        .state()
        .outputs
        .iter()
        .fold(Rect::default(), |all, o| {
            let (w, h) = (o.rect.x + o.rect.w, o.rect.y + o.rect.h);
            Rect::new(0, 0, all.w.max(w), all.h.max(h))
        });
    if !matches!(what, Screenshot::Screen) {
        let asked = paw_core::launch::app_env(
            std::process::Command::new("slurp").args(["-f", "%x %y %w %h"]),
        )
        .output();
        match asked {
            Ok(chosen) => {
                let text = String::from_utf8_lossy(&chosen.stdout).into_owned();
                let numbers: Vec<i32> = text
                    .split(' ')
                    .filter_map(|n| n.trim().parse().ok())
                    .collect();
                let [x, y, w, h] = numbers[..] else {
                    // Escape.
                    return;
                };
                rect = Rect::new(x, y, w, h);
                // For its lines to be gone from the picture.
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(_) => note = " (install slurp to choose an area)",
        }
    }
    let save = || -> anyhow::Result<PathBuf> {
        let pixels = client.capture(None, rect);
        let mut pixels = pixels.ok_or(anyhow::anyhow!("the screen was not read"))?;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        let picture = image::RgbaImage::from_raw(rect.w as u32, rect.h as u32, pixels)
            .ok_or(anyhow::anyhow!("not all of the screen was read"))?;
        let home = std::env::var_os("HOME").unwrap_or_default();
        let asked = std::process::Command::new("xdg-user-dir")
            .arg("PICTURES")
            .output();
        let folder = asked
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let folder = match folder {
            // The home folder itself: none is set.
            Some(folder) if !folder.is_empty() && home != *folder => PathBuf::from(folder),
            _ => PathBuf::from(&home).join("Pictures"),
        };
        let folder = folder.join("Screenshots");
        std::fs::create_dir_all(&folder)?;
        let now = jiff::Zoned::now().strftime("%Y-%m-%d %H-%M-%S%.3f");
        let path = folder.join(format!("Screenshot {now}.png"));
        picture.save(&path)?;
        Ok(path)
    };
    match save() {
        Ok(path) => tell("Screenshot saved", &format!("{}{note}", path.display())),
        Err(err) => tell("No screenshot", &format!("{err:#}")),
    }
}

/// The launcher key held now is part of a gesture with the mouse: letting
/// it go is not a tap. (On X11 the watch sees the mouse buttons itself.)
pub fn launcher_key_used() {
    #[cfg(windows)]
    paw_win32::win_key::used();
}

/// The sound output; `None` without a device (or platform support). Blocks
/// on system calls: call from a background task.
pub fn audio_state() -> Option<paw_core::AudioState> {
    #[cfg(windows)]
    {
        paw_win32::audio::state()
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::audio::state()
    }
}

/// Changes the sound output off the UI thread.
pub enum AudioChange {
    Volume(f32),
    Muted(bool),
    Output(String),
}

pub fn change_audio(change: AudioChange) {
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Mutex, OnceLock};
    // One worker, so changes apply in order; a run of volume changes (a
    // slider drag) is applied as its last value.
    static WORKER: OnceLock<Mutex<Sender<AudioChange>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<AudioChange>();
        let spawned = std::thread::Builder::new()
            .name("paw-audio".into())
            .spawn(move || {
                while let Ok(mut change) = rx.recv() {
                    while let Ok(next) = rx.try_recv() {
                        if matches!(
                            (&change, &next),
                            (AudioChange::Volume(_), AudioChange::Volume(_))
                        ) {
                            change = next;
                        } else {
                            apply_audio(change);
                            change = next;
                        }
                    }
                    apply_audio(change);
                }
            });
        if let Err(err) = spawned {
            log::error!("audio thread: {err}");
        }
        Mutex::new(tx)
    });
    let _ = worker.lock().unwrap().send(change);
}

fn apply_audio(change: AudioChange) {
    #[cfg(windows)]
    {
        let result = match change {
            AudioChange::Volume(v) => paw_win32::audio::set_volume(v),
            AudioChange::Muted(m) => paw_win32::audio::set_muted(m),
            AudioChange::Output(id) => paw_win32::audio::set_default_output(&id),
        };
        if let Err(err) = result {
            log::warn!("changing sound output: {err}");
        }
    }
    #[cfg(not(windows))]
    {
        let result = match change {
            AudioChange::Volume(v) => paw_freedesktop::audio::set_volume(v),
            AudioChange::Muted(m) => paw_freedesktop::audio::set_muted(m),
            AudioChange::Output(id) => paw_freedesktop::audio::set_default_output(&id),
        };
        if let Err(err) = result {
            log::warn!("changing sound output: {err}");
        }
    }
}

/// Louder by so many steps, or quieter: the volume keys, where they come to
/// the shell itself.
#[cfg(not(windows))]
pub fn step_volume(steps: i32) {
    change_from_now(move |now| {
        AudioChange::Volume((now.volume + steps as f32 * 0.05).clamp(0., 1.))
    });
}

#[cfg(not(windows))]
pub fn toggle_muted() {
    change_from_now(|now| AudioChange::Muted(!now.muted));
}

/// One change after another: each goes by what the last one left.
#[cfg(not(windows))]
fn change_from_now(change: impl FnOnce(&paw_core::AudioState) -> AudioChange + Send + 'static) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    run_detached("paw-volume", move || {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(now) = audio_state() {
            apply_audio(change(&now));
        }
    });
}

#[cfg(not(windows))]
pub fn toggle_microphone() {
    launch_first(
        &[("pactl", &["set-source-mute", "@DEFAULT_SOURCE@", "toggle"])],
        "program for the microphone (pactl)",
    );
}

/// The display brighter by so many steps, or darker.
#[cfg(not(windows))]
pub fn step_brightness(steps: i32) {
    let programs: &[(&str, &[&str])] = if steps > 0 {
        &[
            ("brightnessctl", &["set", "+6%"]),
            ("light", &["-A", "6"]),
            ("xbacklight", &["-inc", "6"]),
            ("backlight", &["incr", "6"]),
        ]
    } else {
        &[
            ("brightnessctl", &["set", "6%-"]),
            ("light", &["-U", "6"]),
            ("xbacklight", &["-dec", "6"]),
            ("backlight", &["decr", "6"]),
        ]
    };
    launch_first(programs, "program for the brightness (brightnessctl)");
}

/// Opens the optical drives.
#[cfg(not(windows))]
pub fn eject_discs() {
    launch_first(
        &[("eject", &[]), ("cdcontrol", &["eject"])],
        "program that ejects discs",
    );
}

/// Opens the system's sound settings.
pub fn open_sound_settings() {
    #[cfg(windows)]
    launch("ms-settings:sound", &[]);
    #[cfg(not(windows))]
    if !freedesktop_settings(paw_freedesktop::home::SettingsPage::Sound)
        && paw_freedesktop::on_path("pavucontrol")
    {
        launch("pavucontrol", &[]);
    }
}

/// Opens the system's settings of the touchpad.
pub fn touchpad_settings() {
    #[cfg(windows)]
    launch("ms-settings:devices-touchpad", &[]);
}

/// Opens the system's desktop background settings.
pub fn open_background_settings() {
    #[cfg(windows)]
    run_detached("paw-settings", || {
        if let Err(err) = paw_win32::system::launch("ms-settings:personalization-background", &[]) {
            log::info!("{err:#}; opening the Control Panel instead");
            let _ = paw_win32::system::launch(
                "control.exe",
                &["/name".into(), "Microsoft.Personalization".into()],
            );
        }
    });
    #[cfg(not(windows))]
    freedesktop_settings(paw_freedesktop::home::SettingsPage::Background);
}

/// A page of the system's settings the shell links to (Control Center's
/// tiles); each platform knows where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPage {
    Network,
    WiFi,
    Bluetooth,
    Wallpaper,
}

/// Opens a page of the system's settings.
pub fn open_settings_page(page: SettingsPage) {
    #[cfg(windows)]
    launch(
        match page {
            SettingsPage::Network => "ms-settings:network",
            SettingsPage::WiFi => "ms-settings:network-wifi",
            SettingsPage::Bluetooth => "ms-settings:bluetooth",
            SettingsPage::Wallpaper => "ms-settings:personalization-background",
        },
        &[],
    );
    #[cfg(not(windows))]
    freedesktop_settings(match page {
        SettingsPage::Network => paw_freedesktop::home::SettingsPage::Network,
        SettingsPage::WiFi => paw_freedesktop::home::SettingsPage::WiFi,
        SettingsPage::Bluetooth => paw_freedesktop::home::SettingsPage::Bluetooth,
        SettingsPage::Wallpaper => paw_freedesktop::home::SettingsPage::Background,
    });
}

/// What "Show in …" names: the platform's file manager.
pub const FILE_MANAGER: &str = if cfg!(windows) {
    "File Explorer"
} else {
    "File Manager"
};

/// Opens the system settings. On Windows the Settings app is a UWP app,
/// which cannot start while Explorer is not the shell: then the Control
/// Panel opens instead.
pub fn open_system_settings() {
    #[cfg(windows)]
    run_detached("paw-settings", || {
        if let Err(err) = paw_win32::system::launch("ms-settings:", &[]) {
            log::info!("{err:#}; opening the Control Panel instead");
            if let Err(err) = paw_win32::system::launch("control.exe", &[]) {
                log::error!("cannot open settings: {err:#}");
            }
        }
    });
    #[cfg(not(windows))]
    freedesktop_settings(paw_freedesktop::home::SettingsPage::Main);
}

/// Opens the settings app at `page`: the home desktop's, so that what is
/// changed there is what PawShell follows. Returns whether one was found.
#[cfg(not(windows))]
fn freedesktop_settings(page: paw_freedesktop::home::SettingsPage) -> bool {
    let Some(command) = paw_freedesktop::home::settings_app(page) else {
        log::warn!("no settings app found");
        return false;
    };
    let mut process = std::process::Command::new(&command[0]);
    paw_core::launch::app_env(process.args(&command[1..]));
    if let Err(err) = paw_freedesktop::spawn(&mut process) {
        log::error!("{}: {err}", command[0]);
    }
    true
}

/// The name (as in `XDG_CURRENT_DESKTOP`) of the desktop environment the
/// shell follows, chosen as `setting` says; none on Windows.
pub fn home_desktop_name(setting: paw_core::config::HomeDesktop) -> Option<&'static str> {
    #[cfg(windows)]
    {
        let _ = setting;
        None
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::home::configure(setting);
        paw_freedesktop::home::home().desktop.map(|d| d.name())
    }
}

/// Dresses the session's window manager (Openbox, when the session made
/// it PawShell's) as the home desktop dresses windows; with `reload`, tells
/// it when something changed. Reads settings and files: on a thread of its
/// own, unless `reload` is off (the session script's `--openbox`, waiting
/// for it).
pub fn style_window_manager(reload: bool) {
    #[cfg(windows)]
    let _ = reload;
    #[cfg(not(windows))]
    {
        let style = move || {
            let look = paw_freedesktop::home::window_look();
            if let Some(client) = wayland() {
                let look = wayland_look(look);
                client.tell(&paw_wayland::ipc::Request::SetLook(look));
                return;
            }
            match paw_freedesktop::openbox::apply(&look) {
                Ok(true) if reload => paw_freedesktop::openbox::reconfigure(),
                Ok(_) => {}
                Err(err) => log::warn!("window frames: {err:#}"),
            }
        };
        if reload {
            let _ = std::thread::Builder::new()
                .name("paw-wm-look".into())
                .spawn(style);
        } else {
            style();
        }
    }
}

/// The title bars our compositor draws, as it takes them.
#[cfg(unix)]
fn wayland_look(look: paw_freedesktop::home::WindowLook) -> paw_wayland::ipc::Look {
    use paw_freedesktop::home::TitleButton;
    let letters = |buttons: &[TitleButton]| -> String {
        let letter = |b: &TitleButton| match b {
            TitleButton::Minimize => Some('I'),
            TitleButton::Maximize => Some('M'),
            TitleButton::Close => Some('C'),
            _ => None,
        };
        buttons.iter().filter_map(letter).collect()
    };
    let (title, text) = match (&look.colors, look.dark) {
        (Some(c), _) => (c.title, c.text),
        // As the Openbox theme has them.
        (None, true) => ([0x303030, 0x242424], [0xffffff, 0x8b8b8b]),
        (None, false) => ([0xebebeb, 0xfafafa], [0x2e2e2e, 0x9a9a9a]),
    };
    paw_wayland::ipc::Look {
        title,
        text,
        left: letters(&look.buttons.left),
        right: letters(&look.buttons.right),
        font: look.font,
    }
}

/// Chooses the desktop environment whose settings the shell follows
/// (freedesktop: `desktop.home`); before anything reads them.
pub fn configure_home(setting: paw_core::config::HomeDesktop) {
    #[cfg(windows)]
    let _ = setting;
    #[cfg(not(windows))]
    paw_freedesktop::home::configure(setting);
}

/// Where (physical px) full-screen apps are on top, a place for each
/// monitor that has one: the dock steps aside there. Windows: the taskbar's
/// own rule (see `paw_win32::system::fullscreen_monitors`); freedesktop:
/// `_NET_WM_STATE_FULLSCREEN` (EWMH also lets the window manager raise such
/// windows above docks).
pub fn fullscreen_screens() -> Vec<Frame> {
    #[cfg(windows)]
    {
        paw_win32::system::fullscreen_monitors()
            .into_iter()
            .map(|r| (r.left, r.top, r.right - r.left, r.bottom - r.top))
            .collect()
    }
    #[cfg(not(windows))]
    {
        if let Some(client) = wayland() {
            let state = client.state();
            let full = (state.windows.iter())
                .filter(|w| w.fullscreen && !w.minimized && w.desktop == state.desktop);
            return full.map(|w| from_wayland(w.rect)).collect();
        }
        let client = x11_roles();
        client
            .and_then(|client| client.fullscreen().ok())
            .unwrap_or_default()
    }
}

/// Drags a file out to other programs, as the file manager does. Runs a
/// modal loop until the drop: call it with the button down, from a task,
/// not inside an event handler.
pub fn drag_file(path: &Path) {
    #[cfg(windows)]
    {
        paw_win32::trash::drag_file(path);
    }
    #[cfg(not(windows))]
    {
        // XDND as a source needs the X server connection GPUI owns.
        let _ = path;
    }
}

/// Moves files to the Trash (off the UI thread).
pub fn trash_files(paths: Vec<PathBuf>) {
    run_detached("paw-trash-files", move || trash_files_now(paths));
}

pub fn trash_files_now(paths: Vec<PathBuf>) {
    #[cfg(windows)]
    paw_win32::trash::recycle(&paths);
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("gio")
            .arg("trash")
            .args(&paths)
            .status();
    }
}

/// Moves files into a folder (copies across drives), off the UI thread.
pub fn move_files_into(paths: Vec<PathBuf>, folder: PathBuf) {
    run_detached("paw-move-files", move || move_files_now(paths, folder));
}

/// Blocking counterpart for callers tracking completion on their own worker.
pub fn move_files_now(paths: Vec<PathBuf>, folder: PathBuf) {
    #[cfg(windows)]
    paw_win32::trash::move_into(&paths, &folder);
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("mv")
            .arg("-n")
            .args(&paths)
            .arg(&folder)
            .status();
    }
}

/// Where the mouse pointer is (physical px), where the platform tells.
pub fn cursor_position() -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        paw_win32::system::cursor_position()
    }
    #[cfg(not(windows))]
    {
        if let Some(client) = wayland() {
            let at = client.pointer()?;
            let (x, y, ..) = from_wayland(paw_wayland::ipc::Rect::new(at.x, at.y, 0, 0));
            return Some((x, y));
        }
        x11_roles()?.cursor_position()
    }
}

/// Whether shaking the mouse makes the cursor grow, to find it.
pub fn set_shake_to_find(on: bool) {
    #[cfg(windows)]
    paw_win32::pointer::set_shake_to_find(on);
    #[cfg(not(windows))]
    if wayland().is_none() {
        paw_x11::pointer::set_shake_to_find(on);
    }
}

/// Whether an app has the screen exclusively, so that raising a window over
/// it would minimize it.
pub fn exclusive_fullscreen() -> bool {
    #[cfg(windows)]
    {
        paw_win32::system::exclusive_fullscreen()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether an app has the pointer to itself (a game turning the view with
/// the mouse): where it is then says nothing of what the user points at.
pub fn pointer_held() -> bool {
    #[cfg(windows)]
    {
        paw_win32::system::pointer_held().is_some()
    }
    #[cfg(not(windows))]
    {
        let held = wayland().and_then(|client| client.pointer());
        held.is_some_and(|p| p.held)
    }
}

/// Whether the Trash has anything in it (`None`: cannot tell).
pub fn trash_full() -> Option<bool> {
    #[cfg(windows)]
    {
        paw_win32::trash::is_full()
    }
    #[cfg(not(windows))]
    {
        // No Trash folder yet: nothing was ever thrown away.
        let files = dirs::data_dir()?.join("Trash/files");
        match std::fs::read_dir(files) {
            Ok(mut read) => Some(read.next().is_some()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }
}

/// The Trash's icon, empty or full (the system's own).
pub fn trash_icon(full: bool, size: u32) -> Option<IconData> {
    #[cfg(windows)]
    {
        paw_win32::trash::icon(full, size)
    }
    #[cfg(not(windows))]
    {
        let names: &[&str] = if full {
            &["user-trash-full", "user-trash"]
        } else {
            &["user-trash"]
        };
        paw_freedesktop::icons::load(names, size)
    }
}

pub fn open_trash() {
    #[cfg(windows)]
    launch("shell:RecycleBinFolder", &[]);
    #[cfg(not(windows))]
    launch("xdg-open", &["trash:///".to_string()]);
}

/// Empties the Trash (Windows asks first, in its own dialog).
pub fn empty_trash() {
    #[cfg(windows)]
    run_detached("paw-empty-trash", paw_win32::trash::empty);
    #[cfg(not(windows))]
    run_detached("paw-empty-trash", || {
        if let Some(trash) = dirs::data_dir().map(|d| d.join("Trash")) {
            for dir in ["files", "info"] {
                let _ = std::fs::remove_dir_all(trash.join(dir));
                let _ = std::fs::create_dir_all(trash.join(dir));
            }
        }
    });
}

/// Asks for a folder (the system's dialog, off the UI thread) and hands
/// it to `chosen` on the UI thread.
pub fn pick_folder(cx: &mut gpui::App, chosen: impl FnOnce(PathBuf, &mut gpui::App) + 'static) {
    pick_folder_with_title("Add a Folder to the Dock", cx, chosen);
}

pub fn pick_folder_with_title(
    title: &'static str,
    cx: &mut gpui::App,
    chosen: impl FnOnce(PathBuf, &mut gpui::App) + 'static,
) {
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new()
        .name("paw-pick-folder".into())
        .spawn(move || {
            #[cfg(windows)]
            let path = paw_win32::trash::pick_folder(title);
            #[cfg(not(windows))]
            let path = pick_folder_freedesktop(title);
            let _ = tx.send(path);
        });
    if spawned.is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        if let Ok(Some(path)) = rx.await {
            cx.update(|cx| chosen(path, cx));
        }
    })
    .detach();
}

/// The folder dialog of the desktop's toolkit: zenity (GTK) or kdialog.
#[cfg(not(windows))]
fn pick_folder_freedesktop(title: &str) -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let home = home.to_string_lossy();
    let (program, args): (&str, Vec<&str>) = if paw_freedesktop::on_path("zenity") {
        (
            "zenity",
            vec!["--file-selection", "--directory", "--title", title],
        )
    } else if paw_freedesktop::on_path("kdialog") {
        (
            "kdialog",
            vec!["--getexistingdirectory", &home, "--title", title],
        )
    } else {
        log::warn!("no folder dialog (zenity, kdialog) installed");
        return None;
    };
    let out = std::process::Command::new(program)
        .args(args)
        .current_dir(&*home)
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !path.is_empty()).then(|| PathBuf::from(path))
}

/// What is in a folder, newest first (by when it arrived there), hidden
/// files left out; at most `limit`.
pub fn folder_entries(dir: &Path, limit: usize) -> Vec<FolderEntry> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<FolderEntry> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().ok()?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const HIDDEN: u32 = 0x2;
                const SYSTEM: u32 = 0x4;
                if meta.file_attributes() & (HIDDEN | SYSTEM) != 0 {
                    return None;
                }
            }
            if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
                return None;
            }
            // A download's creation time is when it arrived.
            let when = meta.created().or_else(|_| meta.modified()).ok();
            Some(FolderEntry {
                name,
                path: e.path(),
                is_dir: meta.is_dir(),
                when,
            })
        })
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.when));
    entries.truncate(limit);
    entries
}

pub struct FolderEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub when: Option<std::time::SystemTime>,
}

/// Opens the system's task manager: Windows' own, or the first of the
/// usual freedesktop ones that is installed (a terminal with `top` last).
pub fn open_task_manager() {
    #[cfg(windows)]
    launch("taskmgr.exe", &[]);
    #[cfg(not(windows))]
    {
        let candidates: &[(&str, &[&str])] = &[
            ("gnome-system-monitor", &[]),
            ("plasma-systemmonitor", &[]),
            ("xfce4-taskmanager", &[]),
            ("mate-system-monitor", &[]),
            ("lxtask", &[]),
            ("x-terminal-emulator", &["-e", "top"]),
            ("xterm", &["-e", "top"]),
        ];
        launch_first(candidates, "task manager");
    }
}

/// Starts the first of these programs that is installed.
#[cfg(not(windows))]
fn launch_first(programs: &[(&str, &[&str])], what: &str) {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = programs
        .iter()
        .find(|(name, _)| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()));
    match found {
        Some((name, args)) => launch(
            name,
            &args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        ),
        None => log::warn!("no {what} found"),
    }
}

/// Starts feeding the platform's own notifications into `events`, where no
/// one else shows them (Windows without Explorer).
pub fn watch_system_notifications(events: paw_core::EventSender) {
    #[cfg(windows)]
    paw_win32::toasts::start(events);
    #[cfg(not(windows))]
    paw_freedesktop::notify::start(events);
}

/// A click on a notification banner.
pub fn open_notification(target: &paw_core::NotificationTarget) {
    match target {
        paw_core::NotificationTarget::None => {}
        paw_core::NotificationTarget::Tray(id) => {
            #[cfg(windows)]
            paw_win32::tray::balloon_clicked(*id);
            #[cfg(not(windows))]
            let _ = id;
        }
        paw_core::NotificationTarget::Launch(target) => launch(target, &[]),
    }
}

/// Opens a link with the app for its kind.
pub fn open_link(link: &str) {
    launch(link, &[]);
}

/// Radios, network and media for Control Center; blocks (background task).
pub fn controls_state() -> paw_core::ControlsState {
    #[cfg(windows)]
    {
        paw_win32::controls::state()
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::controls::state()
    }
}

/// Turns a radio on or off, off the UI thread.
pub fn set_radio(kind: paw_core::RadioKind, on: bool) {
    run_detached("paw-radio", move || {
        #[cfg(windows)]
        if let Err(err) = paw_win32::controls::set_radio(kind, on) {
            log::warn!("{kind:?} radio: {err}");
        }
        #[cfg(not(windows))]
        if let Err(err) = paw_freedesktop::controls::set_radio(kind, on) {
            log::warn!("{kind:?} radio: {err}");
        }
    });
}

/// What plays now; blocks (background thread).
pub fn now_playing() -> Option<paw_core::NowPlaying> {
    #[cfg(windows)]
    {
        paw_win32::controls::playing()
    }
    #[cfg(not(windows))]
    {
        paw_freedesktop::controls::now_playing()
    }
}

/// Play/pause, next, previous for the current media session.
pub fn media(command: paw_core::MediaCommand) {
    run_detached("paw-media", move || {
        #[cfg(windows)]
        if let Err(err) = paw_win32::controls::media(command) {
            log::warn!("media {command:?}: {err}");
        }
        #[cfg(not(windows))]
        if let Err(err) = paw_freedesktop::controls::media(command) {
            log::warn!("media {command:?}: {err}");
        }
    });
}

fn run_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(work) {
        log::error!("{name} thread: {err}");
    }
}
