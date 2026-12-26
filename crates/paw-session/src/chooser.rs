//! The session chooser screen and the session it starts.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use gpui::{
    Animation, AnimationExt as _, App, AppContext as _, Context, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseMoveEvent, ObjectFit, ParentElement,
    Pixels, Point, Render, RenderImage, SharedString, StatefulInteractiveElement, Styled,
    StyledImage, Task, TaskExt as _, Window, WindowBounds, WindowKind, WindowOptions, div,
    ease_in_out, hsla, img, prelude::FluentBuilder, px,
};
use paw_core::config::{Config, SessionKind};
use paw_ui::{PAW_FRAME_MS, PAW_FRAMES};
use paw_win32::session;

const FONT: &str = ".SystemUIFont";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Session(SessionKind),
    SignOut,
}

const SESSIONS: [SessionKind; 2] = [SessionKind::PawShell, SessionKind::Native];

pub fn run(preview: bool) {
    let config = Config::load_or_create();
    // Shift, Ctrl or Alt held at sign-in: the choice, without a countdown,
    // even when set to skip it.
    let held = session::modifier_held();
    let skip_chooser = !preview && config.session.timeout_secs == 0 && !held;
    gpui_platform::application()
        .with_assets(paw_ui::Assets)
        // We live on in the background while the session runs.
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            if skip_chooser {
                start(Choice::Session(config.session.default), preview, cx);
            } else {
                let countdown = (!held).then_some(config.session.timeout_secs);
                open_chooser(countdown, preview, cx);
            }
        });
}

/// Shows the chooser; `countdown` seconds until the default starts (`None`:
/// wait for the user, as after quitting PawShell).
fn open_chooser(countdown: Option<u32>, preview: bool, cx: &mut App) {
    let Some(display) = cx.primary_display() else {
        log::error!("no display");
        cx.quit();
        return;
    };
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(display.bounds())),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            app_id: Some("pawsession".into()),
            ..Default::default()
        },
        move |window, cx| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) =
                HasWindowHandle::window_handle(window).map(|h| h.as_raw())
            {
                paw_win32::shell_role::ensure_shown(h.hwnd.get());
            }
            window.activate_window();
            cx.new(|cx| ChooserView::new(countdown, preview, window, cx))
        },
    )
    .detach_and_log_err(cx);
}

/// Starts a session. PawShell is supervised: when it exits, the chooser
/// returns.
fn start(choice: Choice, preview: bool, cx: &mut App) {
    if preview {
        println!("chosen: {choice:?}");
        cx.quit();
        return;
    }
    match choice {
        Choice::Session(SessionKind::PawShell) => start_pawshell(cx),
        Choice::Session(SessionKind::Native) => {
            cx.spawn(async move |cx| {
                let result = cx
                    .background_spawn(async move { session::start_explorer_shell() })
                    .await;
                if let Err(err) = result {
                    log::error!("cannot start Explorer: {err:#}");
                    cx.update(|cx| open_chooser(None, false, cx));
                }
                // Explorer is the session now; we idle in the background.
            })
            .detach();
        }
        Choice::SignOut => {
            if let Err(err) = session::sign_out() {
                log::error!("sign out failed: {err:#}");
            }
            cx.quit();
        }
    }
}

/// Exit code with which PawShell asks to be started again at once.
const RESTART_EXIT_CODE: i32 = 75;

thread_local! {
    static STARTUP_DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn start_pawshell(cx: &mut App) {
    let exe = std::env::current_exe()
        .map(|p| p.with_file_name("pawshell.exe"))
        .unwrap_or_else(|_| PathBuf::from("pawshell.exe"));
    // Variables set since sign-in (or since PawShell last started).
    session::refresh_environment();
    let mut command = std::process::Command::new(&exe);
    command.current_dir(paw_win32::system::home());
    command.env("PAWSHELL_SUPERVISED", "1");
    if let Some(log) = crate::log_file("pawshell.log") {
        command.stderr(log);
    }
    let started = std::time::Instant::now();
    let spawned_at = std::time::SystemTime::now();
    match command.spawn() {
        Ok(mut child) => {
            log::info!("started {}", exe.display());
            // Programs set to start at sign-in, once per session; after
            // PawShell so their tray icons find the notification area.
            if !STARTUP_DONE.replace(true) {
                cx.spawn(async move |cx| {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    if let Some(n) = cx.background_spawn(async { session_startup() }).await {
                        log::info!("started {n} startup programs");
                    }
                })
                .detach();
            }
            cx.spawn(async move |cx| {
                let status = cx.background_spawn(async move { child.wait() }).await;
                log::info!("PawShell exited: {status:?}");
                for report in paw_ui::crash::reports_since(spawned_at) {
                    log::error!("PawShell crash report: {}", report.display());
                }
                let code = status.ok().and_then(|s| s.code());
                if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
                    paw_win32::immersive::judge_exit(
                        &std::path::PathBuf::from(dir).join("PawShell"),
                        code,
                    );
                }
                if code == Some(session::SESSION_END_EXIT_CODE) || session::ending() {
                    // Windows ends us too. A program started now would only
                    // hold that up, or fail with an error box. Still here
                    // after a while, with the shutdown called off: go on.
                    log::info!("the Windows session ends");
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_secs(10))
                            .await;
                        if !session::ending() {
                            break;
                        }
                    }
                    log::warn!("the Windows session did not end; starting PawShell again");
                    cx.update(start_pawshell);
                    return;
                }
                cx.update(|cx| {
                    if code == Some(RESTART_EXIT_CODE) {
                        start_pawshell(cx);
                    } else if code != Some(0) && started.elapsed() > Duration::from_secs(30) {
                        // A crash after a while: just bring it back.
                        log::warn!("PawShell crashed; restarting");
                        start_pawshell(cx);
                    } else {
                        // Quit by the user, or crashing at start: let them choose.
                        open_chooser(None, false, cx);
                    }
                });
            })
            .detach();
        }
        Err(err) => {
            log::error!("cannot start {}: {err}", exe.display());
            open_chooser(None, false, cx);
        }
    }
}

fn session_startup() -> Option<usize> {
    let session = Config::load_or_create().session;
    paw_win32::startup::run_once_per_session(&session.startup_blocked, session.startup_low_priority)
}

/// What the chooser is doing.
#[derive(Clone, Copy)]
enum Phase {
    /// The default starts when the bar is full; moving the mouse starts
    /// it over.
    Countdown { started: Instant, total: Duration },
    /// The user is choosing: no timer.
    Choosing,
}

struct ChooserView {
    /// The session started by default: first, and the one shown alone
    /// during the countdown.
    default: usize,
    selected: usize,
    phase: Phase,
    /// Where the mouse was: a real move (not the one at the window's
    /// appearing) starts the countdown over.
    mouse: Option<Point<Pixels>>,
    preview: bool,
    paw_frame: usize,
    explorer_icon: Option<Arc<RenderImage>>,
    wallpaper: Option<gpui::ImageSource>,
    user: SharedString,
    focus: FocusHandle,
    _tasks: Vec<Task<()>>,
}

const TILE_W: f32 = 210.;
const TILE_H: f32 = 184.;
const TILE_GAP: f32 = 24.;
const BAR_W: f32 = 320.;
/// The paw moving aside and the other sessions coming in.
const REVEAL: Duration = Duration::from_millis(450);

fn session_name(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::PawShell => "PawShell",
        SessionKind::Native => "Windows Explorer",
    }
}

/// The picture of a HEIC wallpaper for now, decoded.
fn heic_picture(path: &std::path::Path, dark: bool) -> anyhow::Result<Arc<RenderImage>> {
    let source = paw_wallpaper::Source::open(path)?;
    let desktop = paw_core::config::Config::load().unwrap_or_default().desktop;
    let conditions = paw_wallpaper::Conditions::now(dark, desktop.location);
    let picture = source.dynamic().map_or(source.primary(), |dynamic| {
        dynamic
            .choose(desktop.wallpaper_mode, source.primary(), &conditions)
            .picture
    });
    let image = source.decode(picture)?.into_rgba8();
    let (width, height) = image.dimensions();
    let mut bgra = image.into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    paw_ui::render_image(paw_core::IconData {
        width,
        height,
        bgra,
    })
    .context("a picture of the wrong size")
}

impl ChooserView {
    fn new(
        countdown: Option<u32>,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let default = Config::load_or_create().session.default;
        let default = SESSIONS.iter().position(|s| *s == default).unwrap_or(0);
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
        let explorer_icon = paw_win32::file_icon(&PathBuf::from(windir).join("explorer.exe"), 128)
            .and_then(paw_ui::render_image);

        let paw = cx.spawn(async move |this, cx| {
            let mut frame = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(PAW_FRAME_MS))
                    .await;
                frame = (frame + 1) % PAW_FRAMES;
                if this
                    .update(cx, |view, cx| {
                        view.paw_frame = frame;
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        // The bar: redrawn while it fills; the default starts when full.
        let clock = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                let done = this.update_in(cx, |view, window, cx| {
                    let Phase::Countdown { started, total } = view.phase else {
                        return false;
                    };
                    if started.elapsed() >= total {
                        view.choose(Choice::Session(SESSIONS[view.default]), window, cx);
                        return true;
                    }
                    cx.notify();
                    false
                });
                if matches!(done, Ok(true) | Err(_)) {
                    break;
                }
            }
        });

        let phase = match countdown.filter(|&c| c > 0) {
            Some(secs) => Phase::Countdown {
                started: Instant::now(),
                total: Duration::from_secs(secs.into()),
            },
            None => Phase::Choosing,
        };
        // GPUI reads ordinary pictures by itself; HEIC is read here, and of
        // a dynamic wallpaper the picture the shell will show.
        let path = paw_win32::wallpaper::current().image;
        let (heic, ordinary) = match path {
            Some(path) if paw_wallpaper::heif::is_heif_file(&path) => (Some(path), None),
            other => (None, other),
        };
        let dark = paw_win32::appearance::current_appearance()
            .dark
            .unwrap_or(false);
        let dynamic = cx.spawn(async move |this, cx| {
            let Some(path) = heic else {
                return;
            };
            let picture = cx
                .background_spawn(async move { heic_picture(&path, dark) })
                .await;
            match picture {
                Ok(picture) => {
                    let _ = this.update(cx, |view, cx| {
                        view.wallpaper = Some(gpui::ImageSource::Render(picture));
                        cx.notify();
                    });
                }
                Err(err) => log::warn!("reading the wallpaper: {err:#}"),
            }
        });
        ChooserView {
            default,
            selected: default,
            phase,
            mouse: None,
            preview,
            paw_frame: 0,
            explorer_icon,
            wallpaper: ordinary.map(Into::into),
            user: std::env::var("USERNAME").unwrap_or_default().into(),
            focus,
            _tasks: vec![paw, clock, dynamic],
        }
    }

    /// A click or a key: the user is choosing. The countdown stops and the
    /// other sessions come in.
    fn hold(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Countdown { .. }) {
            self.phase = Phase::Choosing;
            cx.notify();
        }
    }

    /// The mouse moved: someone is there, so the countdown starts over.
    fn mouse_moved(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let moved = self
            .mouse
            .replace(position)
            .is_some_and(|old| old != position);
        if moved && let Phase::Countdown { started, .. } = &mut self.phase {
            *started = Instant::now();
            cx.notify();
        }
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if let Choice::Session(kind) = choice
            && !self.preview
        {
            let mut config = Config::load_or_create();
            if config.session.remember_last && config.session.default != kind {
                config.session.default = kind;
                if let Err(err) = config.save() {
                    log::warn!("saving session choice: {err:#}");
                }
            }
        }
        self.phase = Phase::Choosing;
        window.remove_window();
        let preview = self.preview;
        cx.defer(move |cx| start(choice, preview, cx));
    }

    /// The sessions in the order shown: the default first.
    fn order(&self) -> Vec<usize> {
        std::iter::once(self.default)
            .chain((0..SESSIONS.len()).filter(|&i| i != self.default))
            .collect()
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Countdown { .. }) {
            // Any key only opens the choice.
            self.hold(cx);
            return;
        }
        let order = self.order();
        let at = order.iter().position(|&i| i == self.selected).unwrap_or(0);
        match event.keystroke.key.as_str() {
            "left" => self.selected = order[at.saturating_sub(1)],
            "right" => self.selected = order[(at + 1).min(order.len() - 1)],
            "enter" | "space" => {
                self.choose(Choice::Session(SESSIONS[self.selected]), window, cx);
                return;
            }
            _ => return,
        }
        cx.notify();
    }

    fn picture(&self, kind: SessionKind, window: &Window) -> gpui::AnyElement {
        match kind {
            SessionKind::PawShell => img(paw_ui::paw(self.paw_frame, 88., window))
                .size(px(88.))
                .into_any_element(),
            SessionKind::Native => match &self.explorer_icon {
                Some(icon) => img(icon.clone()).size(px(88.)).into_any_element(),
                None => div().size(px(88.)).into_any_element(),
            },
        }
    }

    /// A session's tile. `chrome`: how much of its frame shows (none while
    /// the default is shown alone).
    fn tile(
        &self,
        index: usize,
        chrome: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let kind = SESSIONS[index];
        let selected = self.selected == index;
        let choosing = matches!(self.phase, Phase::Choosing);
        div()
            .id(("session", index))
            .flex_none()
            .w(px(TILE_W))
            .h(px(TILE_H))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .rounded(px(22.))
            .border_1()
            .border_color(white(chrome * if selected { 0.55 } else { 0.12 }))
            .bg(white(chrome * if selected { 0.26 } else { 0.10 }))
            .when(choosing, |d| d.hover(|s| s.bg(white(0.2))))
            .child(self.picture(kind, window))
            .child(div().text_size(px(17.)).child(session_name(kind)))
            .when(choosing, |d| {
                d.on_mouse_move(cx.listener(move |view, _, _, cx| {
                    if view.selected != index {
                        view.selected = index;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose(Choice::Session(kind), window, cx)
                }))
            })
    }
}

fn white(alpha: f32) -> Hsla {
    hsla(0., 0., 1., alpha)
}

impl Render for ChooserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let greeting: SharedString = if self.user.is_empty() {
            "Welcome".into()
        } else {
            format!("Hello, {}", self.user).into()
        };
        let order = self.order();
        let others = order.len() - 1;
        let default_name = session_name(SESSIONS[self.default]);

        // The sessions: the default alone (no frame) while counting down;
        // then it moves aside as the others come in, all framed.
        let row = match self.phase {
            Phase::Countdown { .. } => div()
                .flex()
                .child(self.tile(self.default, 0., window, cx))
                .into_any_element(),
            Phase::Choosing => {
                let first = self.tile(self.default, 1., window, cx);
                let mut rest = div().flex().flex_none().overflow_hidden();
                for &i in &order[1..] {
                    rest = rest.child(div().pl(px(TILE_GAP)).child(self.tile(i, 1., window, cx)));
                }
                let width = others as f32 * (TILE_W + TILE_GAP);
                div()
                    .flex()
                    .child(first.with_animation(
                        "frame-in",
                        Animation::new(REVEAL).with_easing(ease_in_out),
                        |tile, t| tile.opacity(0.6 + 0.4 * t),
                    ))
                    .child(rest.with_animation(
                        "others-in",
                        Animation::new(REVEAL).with_easing(ease_in_out),
                        move |rest, t| rest.w(px(width * t)).opacity(t),
                    ))
                    .into_any_element()
            }
        };

        // Below: the bar and what can be done, or how to choose.
        let below = match self.phase {
            Phase::Countdown { started, total } => {
                // What is left of the wait: a thin light line running back.
                let left = 1. - (started.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.);
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .text_color(white(0.85))
                            .child(format!("Starting {default_name}")),
                    )
                    .child(
                        div()
                            .w(px(BAR_W))
                            .h(px(2.))
                            .rounded_full()
                            .bg(white(0.12))
                            .child(
                                div()
                                    .h_full()
                                    .w(px(BAR_W * left))
                                    .rounded_full()
                                    .bg(white(0.8)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(white(0.6))
                            .child("Click or press any key to choose another session"),
                    )
                    .into_any_element()
            }
            Phase::Choosing => div()
                .text_size(px(15.))
                .text_color(white(0.75))
                .child("Choose a session")
                .with_animation(
                    "hint-in",
                    Animation::new(REVEAL).with_easing(ease_in_out),
                    |d, t| d.opacity(t),
                )
                .into_any_element(),
        };

        div()
            .id("chooser")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_move(
                cx.listener(|view, e: &MouseMoveEvent, _, cx| view.mouse_moved(e.position, cx)),
            )
            .on_any_mouse_down(cx.listener(|view, _, _, cx| view.hold(cx)))
            .size_full()
            .relative()
            .font_family(FONT)
            .text_color(white(0.95))
            .bg(hsla(230. / 360., 0.15, 0.12, 1.))
            .when_some(self.wallpaper.clone(), |d, wallpaper| {
                d.child(
                    img(wallpaper)
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(ObjectFit::Cover),
                )
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(hsla(0., 0., 0., 0.45))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(22.))
                    .child(
                        div()
                            .text_size(px(30.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(greeting),
                    )
                    .child(row)
                    .child(below),
            )
            .child(
                div()
                    .id("sign-out")
                    .absolute()
                    .bottom(px(36.))
                    .right(px(40.))
                    .px(px(16.))
                    .py(px(8.))
                    .rounded_full()
                    .bg(white(0.10))
                    .hover(|s| s.bg(white(0.22)))
                    .text_size(px(14.))
                    .child("Sign Out")
                    .on_click(
                        cx.listener(|view, _, window, cx| view.choose(Choice::SignOut, window, cx)),
                    ),
            )
    }
}
