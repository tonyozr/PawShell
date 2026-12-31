//! From the command line to the end of the session.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use paw_wayland::ipc;
use smithay::input::keyboard::XkbConfig;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{EventLoop, Interest, Mode, PostAction};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;

use crate::backend;
use crate::ipc::Hub;
use crate::state::Paw;

const HELP: &str = "\
pawland: PawShell's Wayland compositor

    pawland [WHERE] [-- PROGRAM ARGUMENTS...]

Where it shows:
    (nothing)              the machine's displays; in a window when there is
                           a desktop already
    --drm                  the machine's displays
    --window [WxH]         a window (1280x800)
    --headless [WxH[,...]] nowhere, for tests

PROGRAM is the session: it is given the shell's socket (PAWLAND_SOCKET), and
the compositor ends when it does.

Keyboard layouts: XKB_DEFAULT_LAYOUT, _VARIANT, _MODEL, _OPTIONS.
Scale: PAWLAND_SCALE.";

enum Where {
    Drm,
    Window((i32, i32)),
    Headless(Vec<(i32, i32)>),
}

fn size(text: &str) -> Option<(i32, i32)> {
    let (w, h) = text.split_once('x')?;
    let (w, h) = (w.parse().ok()?, h.parse().ok()?);
    ((1..=16384).contains(&w) && (1..=16384).contains(&h)).then_some((w, h))
}

fn arguments() -> anyhow::Result<Option<(Where, Vec<OsString>)>> {
    let mut args = std::env::args_os().skip(1).peekable();
    let there = ["DISPLAY", "WAYLAND_DISPLAY"];
    let nested = there.iter().any(|v| std::env::var_os(v).is_some());
    let first = (1280, 800);
    let mut place = if nested {
        Where::Window(first)
    } else {
        Where::Drm
    };
    while let Some(arg) = args.next() {
        let mut sizes = || -> anyhow::Result<Option<Vec<(i32, i32)>>> {
            let next = args.peek().and_then(|a| a.to_str());
            let Some(text) = next.filter(|a| !a.starts_with('-')) else {
                return Ok(None);
            };
            let sizes: Option<Vec<_>> = text.split(',').map(size).collect();
            anyhow::ensure!(sizes.is_some(), "not a size: {text}");
            args.next();
            Ok(sizes)
        };
        match arg.to_str() {
            Some("--drm") => place = Where::Drm,
            Some("--window") => place = Where::Window(sizes()?.map_or(first, |s| s[0])),
            Some("--headless") => place = Where::Headless(sizes()?.unwrap_or(vec![first])),
            Some("--") => break,
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Ok(None);
            }
            _ => anyhow::bail!("unknown argument {arg:?}\n\n{HELP}"),
        }
    }
    Ok(Some((place, args.collect())))
}

pub fn run() -> anyhow::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,smithay=warn,cosmic_text=error"),
    )
    .init();
    let Some((place, session)) = arguments()? else {
        return Ok(());
    };
    let mut events: EventLoop<'static, Paw> = EventLoop::try_new()?;
    let handle = events.handle();
    let display: Display<Paw> = Display::new()?;
    let dh = display.handle();

    let socket = ListeningSocketSource::new_auto()?;
    let name = socket.socket_name().to_os_string();
    let runtime = std::env::var_os("XDG_RUNTIME_DIR");
    let runtime = PathBuf::from(runtime.ok_or(anyhow::anyhow!("XDG_RUNTIME_DIR is not set"))?);
    let mut own = OsString::from("pawland-");
    own.push(&name);
    let hub = Hub::listen(runtime.join(own), &handle)?;

    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let (layout, variant) = (var("XKB_DEFAULT_LAYOUT"), var("XKB_DEFAULT_VARIANT"));
    let (model, options) = (var("XKB_DEFAULT_MODEL"), var("XKB_DEFAULT_OPTIONS"));
    let layouts = XkbConfig {
        layout: &layout,
        variant: &variant,
        model: &model,
        options: (!options.is_empty()).then_some(options),
        ..XkbConfig::default()
    };
    let mut paw = Paw::new(dh, handle.clone(), events.get_signal(), &layouts, hub)?;
    let short = layout.split(',').map(str::trim).filter(|l| !l.is_empty());
    paw.input.layouts.0 = short.map(str::to_owned).collect();

    handle
        .insert_source(socket, |stream, _, paw| {
            let state = Paw::client_state(&stream);
            if let Err(err) = paw.dh.insert_client(stream, state) {
                log::warn!("a client: {err}");
            }
        })
        .map_err(|err| anyhow::anyhow!("the Wayland socket: {err}"))?;
    let source = Generic::new(display, Interest::READ, Mode::Level);
    handle
        .insert_source(source, |_, display, paw| {
            // SAFETY: the display is not dropped while the loop runs.
            unsafe { display.get_mut().dispatch_clients(paw)? };
            Ok(PostAction::Continue)
        })
        .map_err(|err| anyhow::anyhow!("Wayland: {err}"))?;

    let nested = !matches!(place, Where::Drm);
    match place {
        Where::Window(size) => backend::window::start(&mut paw, &events, size)?,
        Where::Headless(sizes) => backend::headless::start(&mut paw, &events, &sizes)?,
        Where::Drm => backend::drm::start(&mut paw, &events)?,
    }
    let whole = paw.whole();
    paw.warp(whole.x + whole.w / 2, whole.y + whole.h / 2);
    log::info!("Wayland display {}", name.to_string_lossy());

    if let Some((program, arguments)) = session.split_first() {
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env("WAYLAND_DISPLAY", &name)
            .env(ipc::SOCKET, paw.hub.path())
            .env("XDG_SESSION_TYPE", "wayland")
            // The desktop we are in a window of.
            .env_remove("DISPLAY")
            .env_remove("XAUTHORITY")
            .env_remove("WAYLAND_SOCKET");
        if nested {
            // Its login session is not ours to lock or to end.
            command.env_remove("XDG_SESSION_ID");
        }
        let mut child = command
            .spawn()
            .map_err(|err| anyhow::anyhow!("{}: {err}", program.to_string_lossy()))?;
        let signal = events.get_signal();
        std::thread::Builder::new()
            .name("paw-session".into())
            .spawn(move || {
                match child.wait() {
                    Ok(status) => log::info!("the session's program ended ({status})"),
                    Err(err) => log::warn!("the session's program: {err}"),
                }
                signal.stop();
                signal.wakeup();
            })?;
    }

    events.run(None, &mut paw, |paw| {
        paw.popups.cleanup();
        if std::mem::take(&mut paw.pointer_stale) {
            paw.refresh_pointer();
        }
        paw.tell_state();
        paw.draw_displays();
        paw.serve_captures();
        if let Err(err) = paw.dh.flush_clients() {
            log::warn!("Wayland: {err}");
        }
    })?;
    Ok(())
}
