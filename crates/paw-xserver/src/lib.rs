//! A minimal X11 server for platforms without one (Windows; later Wayland
//! without Xwayland, macOS). Its windows are the platform's own: an X
//! client listing the root window's children finds the native top-level
//! windows, reads their names, classes and pixels, and moves, raises,
//! minimizes or focuses them.
//!
//! Started by the shell when there is no X display; apps the shell starts
//! then find it through `DISPLAY`. The core protocol and the extensions
//! today's toolkits need (XKB, XInput 2, SYNC, Present): GPUI apps such as
//! Zed run on it, here or over `ssh -X`.
//! Windows X clients make are shown by the host: `ui` opens a GPUI window
//! for each top-level and paints what the client drew (kept as primitives,
//! see `draw`) with GPUI.

mod atoms;
mod auth;
pub mod draw;
mod keymap;
pub mod native;
mod peer;
mod pixels;
mod server;
pub mod ui;
/// The look told to clients: `paw-x11`'s, shared with PawShell's session.
pub use paw_x11::xsettings;

pub use server::{
    CursorShape, DockApp, HostAction, HostEvent, Layer, ModState, Pointer, ShapeRect, TopLevel,
    TrayApp, WidgetHints,
};

use std::io;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use native::Native;

/// A running server.
#[derive(Clone)]
pub struct Server {
    shared: Arc<server::Shared>,
    /// The display number (`:N`).
    pub number: u16,
    /// What `DISPLAY` should say for clients on this machine.
    pub env: String,
    /// The Xauthority file holding this server's cookie: clients need it as
    /// `XAUTHORITY` (unless it is the default `~/.Xauthority`).
    pub xauthority: std::path::PathBuf,
}

impl Server {
    /// Measures text the way the host draws it.
    pub fn set_fonts(&self, fonts: Arc<dyn draw::Fonts>) {
        self.shared.set_fonts(fonts);
    }
    /// What the host is told about top-level windows (one receiver).
    pub fn host_events(&self) -> async_channel::Receiver<HostEvent> {
        self.shared.host_events()
    }
    /// First image in the client's _NET_WM_ICON property, as ARGB.
    pub fn window_icon(&self, id: u32) -> Option<(u32, u32, Vec<u32>)> {
        self.shared.window_icon(id)
    }
    pub fn toplevel(&self, id: u32) -> Option<TopLevel> {
        self.shared.toplevel(id)
    }
    /// What to paint for a top-level, bottom to top.
    pub fn scene(&self, id: u32) -> Vec<Layer> {
        self.shared.scene(id)
    }
    /// The host draws the next frame of a top-level (`HostEvent::Frame`).
    pub fn frame(&self, id: u32) {
        self.shared.frame(id);
    }
    pub fn moved(&self, id: u32, x: i32, y: i32) {
        self.shared.host_moved(id, x, y)
    }
    pub fn resized(&self, id: u32, width: u32, height: u32) {
        self.shared.resized(id, width, height)
    }
    /// The host's close button; true when the window may go now.
    pub fn close_requested(&self, id: u32) -> bool {
        self.shared.close_requested(id)
    }
    pub fn pointer(&self, id: u32, input: Pointer, x: i32, y: i32, mods: ModState) {
        self.shared.pointer(id, input, x, y, mods)
    }
    /// A key by the host's name for it ("a", "enter", "left"...).
    /// The pointer's shape over a top-level.
    pub fn cursor(&self, id: u32) -> CursorShape {
        self.shared.cursor(id)
    }

    /// The host's handle (HWND on Windows) of the window showing a
    /// top-level: GetImage reads it, ConfigureWindow moves it.
    pub fn set_handle(&self, id: u32, handle: u64) {
        self.shared.set_handle(id, handle);
    }

    /// The host activated a top-level (or it lost that).
    pub fn activated(&self, id: u32, active: bool) {
        self.shared.activated(id, active);
    }

    /// A dockapp shown as a widget, by the window shown
    /// (`HostEvent::DockApp`).
    pub fn dockapp(&self, id: u32) -> Option<DockApp> {
        self.shared.dockapp(id)
    }

    /// An XEmbed tray icon (`HostEvent::Tray`).
    pub fn tray_app(&self, id: u32) -> Option<TrayApp> {
        self.shared.tray_app(id)
    }

    /// What that icon draws, as straight BGRA.
    pub fn tray_image(&self, id: u32) -> Option<(u32, u32, Vec<u8>)> {
        self.shared.tray_image(id)
    }

    /// What a top-level shows in `area` (x, y, width, height, in its own
    /// coordinates), as straight BGRA: what a host compositing it lays
    /// over what is under it. Fills, polygons and images; text and lines
    /// are left out.
    pub fn picture(&self, id: u32, area: (i32, i32, u32, u32)) -> Option<Vec<u8>> {
        self.shared.picture(id, area)
    }

    /// Tells X clients the host's appearance (light or dark, accent,
    /// contrast) from now on, over what the platform's look says: where
    /// the platform says it some other way than this server reads (a
    /// desktop's settings portal, with the server in front of an X
    /// display whose XSETTINGS do not say it). Called again on a change.
    pub fn set_appearance(&self, appearance: paw_core::Appearance) {
        self.shared.set_appearance(appearance)
    }

    /// Which of its own places the host opens when a client asks
    /// (`HostEvent::Action`): clients are told of these.
    pub fn set_actions(&self, actions: &[HostAction]) {
        server::desktops::set_actions(&self.shared, actions)
    }

    /// The mapped desktop windows (`HostEvent::Desktop`), bottom to top.
    pub fn desktop_windows(&self) -> Vec<u32> {
        self.shared.desktop_windows()
    }

    /// Where a window takes the pointer: its SHAPE input region, relative
    /// to the window (empty: it takes no clicks). None when there is no
    /// such window.
    pub fn input_region(&self, id: u32) -> Option<Vec<ShapeRect>> {
        self.shared.input_region(id)
    }

    /// Cuts off the client owning a window, as `xkill` does: Xlib clients
    /// end on it. False when there is no such window.
    pub fn kill_client(&self, id: u32) -> bool {
        self.shared.kill_client(id)
    }

    pub fn key(&self, id: u32, name: &str, press: bool, mods: ModState) {
        self.shared.key(id, name, press, mods)
    }
}

/// The highest display number tried.
const LAST_DISPLAY: u16 = 63;

/// Starts serving on the first free display number (TCP on this machine
/// only, port 6000 + N; on Unix also the usual socket in /tmp/.X11-unix).
/// Clients must present a MIT-MAGIC-COOKIE-1 made for the run, stored in
/// the Xauthority file (`$XAUTHORITY`, else `~/.Xauthority`).
/// Clients are served on threads of their own.
pub fn start(native: Arc<dyn Native>) -> anyhow::Result<Server> {
    let cookie = auth::new_cookie()?;
    let xauthority = auth::path()?;
    let shared = Arc::new(server::Shared::new(native, cookie));
    shared.refresh_look();
    {
        let shared = shared.clone();
        let watched = shared.clone();
        watched.native_watch(Box::new(move || shared.refresh_look()));
    }
    {
        let shared = shared.clone();
        let watched = shared.clone();
        watched.watch_desktops(Box::new(move || server::desktops::changed(&shared)));
        watched.watch_places();
        watched.watch_clipboard();
        watched.watch_swipes();
    }
    {
        // The pointer over everything, for clients following it (xeyes).
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("paw-x pointer".into())
            .spawn(move || {
                loop {
                    shared.poll_pointer();
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
            })?;
    }
    for number in 0..=LAST_DISPLAY {
        #[cfg(unix)]
        let Some(unix) = unix_socket(number) else {
            continue;
        };
        let Ok(tcp) = TcpListener::bind(("127.0.0.1", 6000 + number)) else {
            continue;
        };
        if let Err(err) = auth::store(&xauthority, number, &cookie) {
            #[cfg(unix)]
            {
                let _ = std::fs::remove_file(format!("/tmp/.X11-unix/X{number}"));
                let _ = std::fs::remove_file(format!("/tmp/.X{number}-lock"));
            }
            anyhow::bail!("cannot write {}: {err}", xauthority.display());
        }
        let clients = Arc::new(AtomicU32::new(1));
        {
            let (shared, clients) = (shared.clone(), clients.clone());
            std::thread::Builder::new()
                .name(format!("paw-x:{number}"))
                .spawn(move || {
                    for stream in tcp.incoming().flatten() {
                        let _ = stream.set_nodelay(true);
                        let (Ok(writer), Ok(closer)) = (stream.try_clone(), stream.try_clone())
                        else {
                            continue;
                        };
                        #[cfg(windows)]
                        for socket in [&stream, &writer, &closer] {
                            keep_from_children(socket);
                        }
                        let close = move || {
                            let _ = closer.shutdown(std::net::Shutdown::Both);
                        };
                        let who = peer::of_tcp(&stream);
                        spawn_client(
                            who,
                            Box::new(stream),
                            Box::new(writer),
                            Box::new(close),
                            &shared,
                            &clients,
                        );
                    }
                })?;
        }
        #[cfg(unix)]
        {
            let (shared, clients) = (shared.clone(), clients.clone());
            std::thread::Builder::new()
                .name(format!("paw-x:{number}-unix"))
                .spawn(move || {
                    for stream in unix.incoming().flatten() {
                        let (Ok(writer), Ok(closer)) = (stream.try_clone(), stream.try_clone())
                        else {
                            continue;
                        };
                        let close = move || {
                            let _ = closer.shutdown(std::net::Shutdown::Both);
                        };
                        let who = peer::of_unix(&stream);
                        spawn_client(
                            who,
                            Box::new(stream),
                            Box::new(writer),
                            Box::new(close),
                            &shared,
                            &clients,
                        );
                    }
                })?;
        }
        let env = if cfg!(unix) {
            format!(":{number}")
        } else {
            format!("127.0.0.1:{number}")
        };
        log::info!("X server on display {env}");
        return Ok(Server {
            shared,
            number,
            env,
            xauthority,
        });
    }
    anyhow::bail!("no free X display number up to :{LAST_DISPLAY}")
}

/// On Windows a copy of a socket (`try_clone`) is a handle the programs
/// this process starts inherit; the socket accepted is not. A program
/// that outlives us would hold the connection open, and the client at
/// its other end would never hear that the server is gone: widgets left
/// by each run of the shell, kept by the tray apps it had started.
#[cfg(windows)]
fn keep_from_children(stream: &std::net::TcpStream) {
    use std::os::windows::io::AsRawSocket as _;
    use windows::Win32::Foundation::{
        HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
    };
    let socket = HANDLE(stream.as_raw_socket() as *mut _);
    if let Err(err) =
        unsafe { SetHandleInformation(socket, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
    {
        log::warn!("X client's socket stays open to programs started: {err}");
    }
}

fn spawn_client(
    who: paw_core::activity::Party,
    reader: Box<dyn io::Read + Send>,
    writer: Box<dyn io::Write + Send>,
    close: Box<dyn Fn() + Send + Sync>,
    shared: &Arc<server::Shared>,
    clients: &AtomicU32,
) {
    let client = clients.fetch_add(1, Ordering::Relaxed);
    let shared = shared.clone();
    let _ = std::thread::Builder::new()
        .name(format!("paw-x-client-{client}"))
        .spawn(move || {
            log::debug!("X client {client} connected");
            if let Err(err) = server::serve(reader, writer, close, &shared, client, &who) {
                log::debug!("X client {client}: {err}");
            }
            log::debug!("X client {client} gone");
        });
}

/// `/tmp/.X11-unix/XN`, when no other server has display N (its lock file
/// or socket). The lock file is ours while we run. What a server that is
/// gone left (a lock whose process ended, a socket nobody answers on) is
/// taken over, as Xorg does: else each run that did not clean up costs a
/// display number.
#[cfg(unix)]
fn unix_socket(number: u16) -> Option<std::os::unix::net::UnixListener> {
    use std::path::Path;
    let lock = format!("/tmp/.X{number}-lock");
    let socket = format!("/tmp/.X11-unix/X{number}");
    let lock_held = Path::new(&lock).exists().then(|| lock_alive(&lock));
    match lock_held {
        Some(true) => return None,
        Some(false) => {
            log::debug!("display :{number}: left by a server that is gone");
            let _ = std::fs::remove_file(&lock);
            let _ = std::fs::remove_file(&socket);
        }
        // No lock (Xwayland keeps none): its socket, if it answers.
        None if Path::new(&socket).exists() => {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return None;
            }
            let _ = std::fs::remove_file(&socket);
        }
        None => {}
    }
    let _ = std::fs::create_dir_all("/tmp/.X11-unix");
    // Whoever makes the file has the number: two servers may start at once.
    let mut held = std::fs::File::create_new(&lock).ok()?;
    std::io::Write::write_all(
        &mut held,
        format!("{:>10}\n", std::process::id()).as_bytes(),
    )
    .ok()?;
    match std::os::unix::net::UnixListener::bind(&socket) {
        Ok(listener) => Some(listener),
        Err(_) => {
            let _ = std::fs::remove_file(&lock);
            None
        }
    }
}

/// Whether the process an X lock file names runs (a lock that does not
/// say which one counts as held).
#[cfg(unix)]
fn lock_alive(lock: &str) -> bool {
    let Some(pid) = std::fs::read_to_string(lock)
        .ok()
        .and_then(|t| t.trim().parse::<libc::pid_t>().ok())
        .filter(|&p| p > 0)
    else {
        return true;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}
