//! PawShell entry point.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod about;
mod apps;
mod apps_cache;
mod battery;
mod center;
mod companions;
mod control;
mod desktop;
mod desktop_files;
mod discover;
mod dock;
mod drag;
mod frost;
mod menu;
mod monitor;
mod motion;
mod notify;
mod pictures;
mod platform;
mod screens;
mod scrollbar;
mod settings;
#[cfg(unix)]
mod share;
mod shortcuts;
mod sound;
mod state;
mod theme;
mod widgets;
mod xdesktop;
mod xtray;

use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, TaskExt as _, WindowBackgroundAppearance, WindowBounds, WindowOptions,
    point, px, size,
};
use paw_core::config::Config;

use crate::desktop::DesktopView;
use crate::dock::DockView;
use crate::platform::ShellRole;
use crate::state::{Backends, ShellState};

fn main() {
    // Libraries' chatter (SVG fonts, D-Bus handshakes) stays out by default.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "info,usvg=error,tiny_skia=error,zbus=warn,tracing=warn,wgpu_hal=error",
    ))
    .init();
    // The session script asks which desktop the session goes with (its
    // XDG_CURRENT_DESKTOP, Qt's theme): the home desktop's name, or nothing.
    // And, before it starts Openbox, for its theme and title bars.
    match std::env::args().nth(1).as_deref() {
        Some("--desktop") => {
            if let Some(name) = platform::home_desktop_name(Config::load_or_create().desktop.home) {
                println!("{name}");
            }
            return;
        }
        Some("--openbox") => {
            platform::configure_home(Config::load_or_create().desktop.home);
            platform::style_window_manager(false);
            return;
        }
        // The desktop portal asks what an app may see of the screen.
        #[cfg(unix)]
        Some("--share-screen") => {
            platform::configure_home(Config::load_or_create().desktop.home);
            share::run();
            return;
        }
        _ => {}
    }
    paw_ui::crash::install("pawshell");
    // What we start inherits it: the user's folder, not System32.
    #[cfg(windows)]
    let _ = std::env::set_current_dir(paw_win32::system::home());

    // One desktop per session. "Restart PawShell" without a supervisor
    // spawns the new copy before the old one has exited: wait a little.
    #[cfg(windows)]
    let _instance = if std::env::var_os("PAWSHELL_MULTI").is_some() {
        None
    } else {
        match paw_win32::instance::acquire("Shell", std::time::Duration::from_secs(10)) {
            Some(instance) => Some(instance),
            None => {
                log::warn!("PawShell is already running in this session; exiting");
                return;
            }
        }
    };

    // Under our own compositor, Wayland is the platform. Apps are not to
    // know of the socket we have to it.
    #[cfg(unix)]
    let on_wayland = paw_wayland::client().is_some();
    #[cfg(not(unix))]
    let on_wayland = false;
    // SAFETY: only the compositor client's thread runs yet, which reads no
    // environment.
    #[cfg(unix)]
    unsafe {
        std::env::remove_var(paw_wayland::ipc::SOCKET)
    };
    // On another's compositor we could not be a shell: X11 then, and GPUI
    // is kept off Wayland.
    #[cfg(not(windows))]
    if !on_wayland && std::env::var_os("DISPLAY").is_some() {
        // SAFETY: single-threaded at this point.
        unsafe { std::env::remove_var("WAYLAND_DISPLAY") };
    }
    // GPUI finds the system's fonts through fontdb, which reads fontconfig's
    // /etc/fonts/fonts.conf. The BSDs keep it under /usr/local/etc: without
    // this, fontdb would scan the font folders blind (no aliases, no
    // sans-serif). The same file fontconfig itself reads, so the apps we
    // start inherit no change.
    #[cfg(not(any(windows, target_os = "linux")))]
    if std::env::var_os("FONTCONFIG_FILE").is_none() {
        let conf = std::path::Path::new("/usr/local/etc/fonts/fonts.conf");
        if !std::path::Path::new("/etc/fonts/fonts.conf").exists() && conf.exists() {
            // SAFETY: single-threaded at this point.
            unsafe { std::env::set_var("FONTCONFIG_FILE", conf) };
        }
    }

    #[allow(unused_mut)]
    let mut config = Config::load_or_create();
    // Development: show the keyboard item in Control Center (in memory only).
    if std::env::var_os("PAWSHELL_DEMO_CC_ITEMS").is_some() {
        config
            .menubar
            .control_center
            .extend([desktop::KEYBOARD_KEY.into(), "tray:demo.exe#1".into()]);
    }
    platform::configure_home(config.desktop.home);
    // Decoded while everything below starts.
    let first_background = state::read_first_background(&config);
    let (events_tx, events_rx) = async_channel::unbounded();
    let mut backends = Backends::default();

    // Before those who report to it.
    let activity = paw_core::activity::listen();

    // Decided before our own X server sets DISPLAY: the X11 backend is for
    // a display that was there already.
    let x11_wanted = !on_wayland && config.x11_wanted();
    let mut x_server = None;
    // On Wayland, as on Windows, X apps have no server but ours.
    let off = config.x11.server == paw_core::config::XServer::Off;
    if config.x_server_wanted() || (on_wayland && !off) {
        // In front of an X display there already (experimental): the shell
        // stays on it and draws our clients' windows there.
        #[cfg(unix)]
        let host = x11_wanted.then(|| config.x11.display.clone());
        #[cfg(unix)]
        let native = match &host {
            Some(display) => paw_xserver::native::x11_display(display.as_deref())
                .inspect_err(|err| log::warn!("X display for our X server: {err:#}"))
                .ok(),
            None => Some(paw_xserver::native::platform()),
        };
        #[cfg(not(unix))]
        let native = Some(paw_xserver::native::platform());
        #[cfg(unix)]
        let in_front = host.is_some();
        #[cfg(not(unix))]
        let in_front = false;
        match native.map(paw_xserver::start) {
            Some(Ok(server)) => {
                let vars = vec![
                    ("DISPLAY".into(), server.env.clone().into()),
                    ("XAUTHORITY".into(), server.xauthority.clone().into()),
                ];
                paw_core::launch::set_widget_env(vars.clone());
                if config.x11.server == paw_core::config::XServer::Widgets {
                    log::info!("X server {} for widgets only", server.env);
                } else if in_front {
                    log::info!(
                        "X server {} in front of the X display (experimental)",
                        server.env
                    );
                    paw_core::launch::set_app_env(vars);
                } else {
                    // Apps started from here find it. SAFETY: nothing reads
                    // the environment concurrently this early (the server's
                    // threads do not).
                    unsafe {
                        std::env::set_var("DISPLAY", &server.env);
                        std::env::set_var("XAUTHORITY", &server.xauthority);
                    }
                }
                x_server = Some(server);
            }
            Some(Err(err)) => log::warn!("X server not started: {err:#}"),
            None => {}
        }
    }

    // X11 first: when it is up, the Win32 backend hides the X server's own
    // mirror windows so X11 apps are not listed twice.
    if x11_wanted {
        match paw_x11::start(
            config.x11.display.as_deref(),
            events_tx.clone(),
            platform::app_namer(),
            platform::app_menus(),
        ) {
            Ok(backend) => {
                backends.x11 = Some(Arc::new(backend));
                #[cfg(unix)]
                if let Err(err) = paw_x11::watch::start(config.x11.display.as_deref()) {
                    log::info!("X11: who looks at whom is not followed: {err:#}");
                }
            }
            Err(err) => log::warn!("X11 backend unavailable: {err:#}"),
        }
        platform::start_xsettings(config.x11.display.as_deref(), config.x11.xsettings);
    }
    #[cfg(unix)]
    if let Some(client) = paw_wayland::client() {
        let namer = platform::wayland_namer();
        let backend =
            paw_wayland::backend::start(client, events_tx.clone(), namer, platform::app_menus());
        backends.wayland = Some(Arc::new(backend));
    }
    // Widgets: our server's dockapps, else (Unix) the display's, taken from
    // its window manager's dock.
    let widget_host = match x_server {
        Some(server) => Some(widgets::Host::Ours(server)),
        #[cfg(unix)]
        None if backends.x11.is_some() => {
            match paw_x11::dockapps::start(config.x11.display.as_deref()) {
                Ok((host, events)) => Some(widgets::Host::xorg(host, events)),
                Err(err) => {
                    log::warn!("widgets unavailable: {err:#}");
                    None
                }
            }
        }
        None => None,
    };

    #[cfg(windows)]
    {
        let skip = if backends.x11.is_some() {
            config
                .x11
                .server_processes
                .iter()
                .map(|s| s.to_lowercase())
                .collect()
        } else {
            Vec::new()
        };
        match paw_win32::start(events_tx.clone(), skip) {
            Ok(backend) => backends.win32 = Some(Arc::new(backend)),
            Err(err) => log::error!("Win32 backend failed: {err:#}"),
        }
        // Without Explorer, we are the notification area.
        if !platform::companion_mode() {
            paw_win32::tray::start(events_tx.clone());
        }
    }
    #[cfg(unix)]
    if !platform::companion_mode() {
        paw_freedesktop::tray::start(events_tx.clone());
        if backends.x11.is_some()
            && let Err(err) =
                paw_x11::dockapps::tray::start(config.x11.display.as_deref(), events_tx.clone())
        {
            log::info!("XEmbed tray unavailable: {err}");
        }
    }
    platform::watch_appearance(events_tx.clone());
    // Do Not Disturb: only after GPUI has taken the UI thread's OLE
    // apartment. An earlier Quiet Hours COM call (even on a worker) still
    // raced with startup when the process was the session shell.
    // Without the platform's shell nobody shows its notifications: we do.
    // PAWSHELL_DEMO_TOASTS shows them next to Explorer too (development).
    if config.menubar.notifications
        && (!platform::companion_mode() || std::env::var_os("PAWSHELL_DEMO_TOASTS").is_some())
    {
        platform::watch_system_notifications(events_tx.clone());
    }

    gpui_platform::application()
        .with_assets(paw_ui::Assets)
        // Menus come and go; the shell stays until asked to quit.
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            // First Quiet Hours read + follow changes once OLE is up.
            notify::sync_from_system();
            platform::watch_do_not_disturb(events_tx.clone());
            drop(events_tx);
            cx.set_global(notify::MenuBarHeight(config.menubar.height));
            let state = cx.new(|cx| ShellState::new(config, backends, first_background, cx));
            // Dockapps are our widgets; our server's other X clients'
            // windows are drawn by GPUI.
            if let Some(host) = widget_host {
                widgets::start(host, state.clone(), cx);
            }
            platform::end_with_session(cx);
            monitor::start(activity, cx);
            desktop_files::start(state.clone(), cx);
            companions::start(state.clone(), cx);
            if std::env::var_os("PAWSHELL_DEMO_CC_ITEMS").is_some() {
                let icon = platform::file_icon(std::path::Path::new(r"C:\Windows\notepad.exe"), 32);
                state.update(cx, |state, cx| {
                    state.apply(
                        paw_core::ShellEvent::TrayUpserted(paw_core::TrayIcon {
                            id: 999,
                            key: "demo.exe#1".into(),
                            app: "Notepad".into(),
                            tooltip: "Notepad\nA demo status icon".into(),
                            icon,
                            command: None,
                        }),
                        cx,
                    )
                });
            }

            // Development: status icons to drag around, of no real apps.
            if std::env::var_os("PAWSHELL_DEMO_STATUS").is_some() {
                for (n, program) in ["notepad", "regedit", "explorer", "write", "hh"]
                    .into_iter()
                    .enumerate()
                {
                    let path = format!(r"C:\Windows\{program}.exe");
                    let icon = platform::file_icon(std::path::Path::new(&path), 32);
                    let event = paw_core::ShellEvent::TrayUpserted(paw_core::TrayIcon {
                        id: 900 + n as u64,
                        key: format!("demo-{program}.exe#1"),
                        app: program.into(),
                        tooltip: format!("{program}\nDemo icon {n}"),
                        icon,
                        command: None,
                    });
                    state.update(cx, |state, cx| state.apply(event, cx));
                }
            }

            battery::start(state.clone(), cx);
            platform::learn_sleep();

            // Backend events -> model.
            cx.spawn({
                let state = state.clone();
                async move |cx| {
                    while let Ok(event) = events_rx.recv().await {
                        state.update(cx, |state, cx| state.apply(event, cx));
                    }
                }
            })
            .detach();

            // Warm the Apps window's list and icons in the background.
            apps::start(state.clone(), cx);
            // Development aid: open Apps with a query, to look at it
            // without touching keyboard or mouse.
            if std::env::var_os("PAWSHELL_DEMO_NOTIFY").is_some() {
                cx.spawn(async move |cx| {
                    for (title, body) in [
                        ("Hello from PawShell", "Notifications look the same on every platform."),
                        ("Second one", "A longer text, to see how two lines of the body fit into the banner and where it is cut off."),
                    ] {
                        cx.background_executor()
                            .timer(std::time::Duration::from_secs(2))
                            .await;
                        cx.update(|cx| {
                            notify::show(
                                paw_core::Notification {
                                    buttons: Vec::new(),
                                    app: "PawShell".into(),
                                    title: title.into(),
                                    body: body.into(),
                                    icon: None,
                                    target: paw_core::NotificationTarget::None,
                                },
                                cx,
                            )
                        });
                    }
                })
                .detach();
            }
            if std::env::var_os("PAWSHELL_DEMO_SOUND").is_some() {
                cx.spawn(async move |cx| {
                    let audio = cx.background_spawn(async { platform::audio_state() }).await;
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(3))
                        .await;
                    if let Some(audio) = audio {
                        cx.update(|cx| {
                            let anchor = gpui::Bounds {
                                origin: gpui::point(gpui::px(1000.), gpui::px(2.)),
                                size: gpui::size(gpui::px(28.), gpui::px(24.)),
                            };
                            sound::toggle(anchor, audio, cx)
                        });
                    }
                })
                .detach();
            }
            // The Settings window, at a section: PAWSHELL_DEMO_SETTINGS=dock.
            if let Ok(section) = std::env::var("PAWSHELL_DEMO_SETTINGS") {
                let state = state.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(3))
                        .await;
                    cx.update(|cx| settings::open_at(&section, state, cx));
                })
                .detach();
            }
            // The Discover window, searching: PAWSHELL_DEMO_DISCOVER=dock
            // (any value; empty: the cards).
            if let Ok(query) = std::env::var("PAWSHELL_DEMO_DISCOVER") {
                let state = state.clone();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(3))
                        .await;
                    cx.update(|cx| discover::show_searching(query, state, cx));
                })
                .detach();
            }
            if std::env::var_os("PAWSHELL_DEMO_ABOUT").is_some() {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(3))
                        .await;
                    cx.update(about::toggle);
                })
                .detach();
            }
            if let Some(query) = std::env::var_os("PAWSHELL_DEMO_APPS") {
                let query = query.to_string_lossy().into_owned();
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(4))
                        .await;
                    cx.update(|cx| apps::open_with_query(query, cx));
                })
                .detach();
            }

            if let Err(err) = open_surfaces(state, cx) {
                log::error!("cannot open shell surfaces: {err:#}");
                cx.quit();
            }
        });
    // Quit (or Restart without pawsession): end here, not by returning from
    // main, whose ExitProcess can hang in the immersive shell's DLLs.
    platform::exit(0);
}

fn open_surfaces(state: gpui::Entity<ShellState>, cx: &mut App) -> anyhow::Result<()> {
    let companion = platform::companion_mode();
    if companion {
        log::info!("another shell is running: companion mode");
    }
    // Next to Explorer the Windows key belongs to Start (but for trying the
    // shortcuts out in development).
    if !companion || std::env::var_os("PAWSHELL_DEMO_SHORTCUTS").is_some() {
        shortcuts::start(state.clone(), cx);
    }
    let immersive = state.read(cx).config.windows.immersive_shell;
    platform::set_shake_to_find(state.read(cx).config.pointer.shake_to_find);

    // A desktop (wallpaper + menu bar) on every monitor.
    let all = screens::all(cx);
    let main = *all.first().ok_or_else(|| anyhow::anyhow!("no display"))?;
    let shell = (!companion).then_some(immersive);
    open_desktop(main, None, shell, state.clone(), cx).detach_and_log_err(cx);
    follow_monitors(state.clone(), cx);

    // The dock, on the primary monitor first.
    let screen = main.bounds();
    let (icon, margin) = {
        let config = &state.read(cx).config.dock;
        (config.icon_size, config.bottom_margin)
    };
    // A first guess; the dock re-places its window once it knows its size.
    let height = px(dock::pill_height(icon));
    let width = px(icon * 4.);
    let bounds = Bounds {
        origin: point(
            screen.origin.x + (screen.size.width - width) / 2.,
            screen.origin.y + screen.size.height - height - px(margin),
        ),
        size: size(width, height),
    };
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: main.panel(ShellRole::Dock, bounds.origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(main.id()),
            // Drawn glass: the system blur cannot follow the dock's rounded shape.
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            let handle = platform::native_handle(window);
            platform::apply_role(handle, ShellRole::Dock);
            cx.new(|cx| DockView::new(state, handle, cx))
        },
    )
    .detach_and_log_err(cx);
    Ok(())
}

/// A monitor's desktop. The main one (`beside` is none) is the shell's
/// window for the platform (`shell`: whether with the immersive one), and
/// stays on the primary monitor whichever that is.
fn open_desktop(
    screen: screens::Screen,
    beside: Option<u64>,
    shell: Option<bool>,
    state: gpui::Entity<ShellState>,
    cx: &mut App,
) -> gpui::Task<anyhow::Result<gpui::WindowHandle<DesktopView>>> {
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(screen.bounds())),
            titlebar: None,
            focus: false,
            show: true,
            kind: screen.panel(ShellRole::Desktop, screen.bounds().origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(screen.id()),
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            let handle = platform::native_handle(window);
            platform::apply_role(handle, ShellRole::Desktop);
            // Not from in here: moving a window sends it messages.
            if let Some(frame) = screens::frame(beside) {
                cx.spawn(async move |_| platform::fill_monitor(handle, frame))
                    .detach();
            }
            if let Some(immersive) = shell {
                platform::enter_shell_mode(handle, immersive);
            }
            cx.new(|cx| {
                let view = DesktopView::new(state, window, cx).beside(beside);
                let mut view = view.with_widgets(beside.is_none(), cx);
                view.follow_monitor(cx);
                view
            })
        },
    )
}

/// The other monitors' desktops come and go with them, and each menu bar
/// keeps to the app on its monitor.
fn follow_monitors(state: gpui::Entity<ShellState>, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut open: Vec<(u64, gpui::WindowHandle<DesktopView>)> = Vec::new();
        loop {
            let all = cx.update(|cx| screens::all(cx));
            let others = all.get(1..).unwrap_or_default();
            open.retain(|(id, window)| {
                let there = others.iter().any(|s| s.monitor == *id);
                if !there {
                    log::info!("a monitor is gone: its desktop is closed");
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
                there
            });
            for screen in others {
                let id = screen.monitor;
                if open.iter().any(|(known, _)| *known == id) {
                    continue;
                }
                let state = state.clone();
                let task = cx.update(|cx| open_desktop(*screen, Some(id), None, state, cx));
                match task.await {
                    Ok(window) => open.push((id, window)),
                    Err(err) => log::error!("another monitor's desktop: {err:#}"),
                }
            }
            cx.update(|cx| state.update(cx, |state, cx| state.follow_monitors(cx)));
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
        }
    })
    .detach();
}
