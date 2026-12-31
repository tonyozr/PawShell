//! The activity monitor: which apps look at the screen or into other apps,
//! learn what is typed, use the camera or the microphone, or act for the
//! user (AI agents do all of it). Its
//! pills are in the menu bar, left of all status icons, one for each kind
//! of access there was; the panel under them says who did what to whom,
//! since PawShell started or since "Clear". Nobody is hindered.
//!
//! Where it is seen: `paw_core::activity` and those that report to it.
//! PawShell's own programs and widgets are a part of the shell, and are not
//! shown.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle, FontWeight, Global,
    Hsla, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Render,
    RenderImage, SharedString, StatefulInteractiveElement, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, canvas, div, img, point,
    prelude::FluentBuilder, px, rgb, size, svg,
};
use paw_core::activity::{self, Deed, Entry, Kind, Log, Party, Report, Way, Whom};

use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const WIDTH: f32 = 380.;
const PAD: f32 = 10.;
const HEADER: f32 = 40.;
const ROW: f32 = 58.;
const GAP: f32 = 6.;
const EMPTY: f32 = 90.;

/// How often it is looked whether something is over.
const LOOK: Duration = Duration::from_millis(500);
/// The pointer rests on a pill so long before the panel opens.
const REST: Duration = Duration::from_millis(350);

/// What there is to know of a program: its app's name and icon.
#[derive(Clone, Default)]
struct Card {
    name: Option<SharedString>,
    icon: Option<Arc<RenderImage>>,
}

#[derive(Default)]
pub struct Monitor {
    log: Log,
    cards: HashMap<PathBuf, Card>,
    /// Runs while something happens, to say when it is over.
    fading: bool,
}

struct MonitorGlobal(Entity<Monitor>);
impl Global for MonitorGlobal {}

/// The monitor, once it is started.
pub fn monitor(cx: &App) -> Option<Entity<Monitor>> {
    cx.try_global::<MonitorGlobal>().map(|g| g.0.clone())
}

/// Shows what comes on `reports`.
pub fn start(reports: async_channel::Receiver<Report>, cx: &mut App) {
    let monitor = cx.new(|_| Monitor::default());
    cx.set_global(MonitorGlobal(monitor.clone()));
    platform::watch_activity();
    cx.spawn(async move |cx| {
        while let Ok(report) = reports.recv().await {
            // Reading of processes is not for this thread.
            let report = cx.background_spawn(async move { settle(report) }).await;
            let Some(report) = report else { continue };
            monitor.update(cx, |monitor, cx| monitor.add(report, cx));
        }
    })
    .detach();
}

/// The report as it is shown; none for what the shell itself does, and for
/// an app's business with itself.
fn settle(mut report: Report) -> Option<Report> {
    // The portal's service takes the pictures; the app it is for asked it.
    if report.who.name.starts_with("xdg-desktop-portal") {
        report.way = Way::Portal;
        if let Some(app) = platform::screen_sharer() {
            report.who = app;
        }
    }
    if activity::is_trusted(&report.who) {
        return None;
    }
    if let Whom::App { pid, name } = &mut report.whom
        && *pid != 0
    {
        if *pid == std::process::id() {
            *name = "PawShell".into();
        } else if let Some(program) = platform::program_of(*pid) {
            // Another process of the same app.
            if report.who.program.as_ref() == Some(&program) {
                return None;
            }
            if let Some(app) = platform::known_app_name(&program) {
                *name = app;
            } else if name.is_empty() {
                let file = program.file_stem().unwrap_or_default();
                *name = file.to_string_lossy().into_owned();
            }
        }
    }
    Some(report)
}

impl Monitor {
    fn add(&mut self, report: Report, cx: &mut Context<Self>) {
        let programs = std::iter::once(&report.who.program);
        let programs = programs.chain(report.who.from.iter().map(|s| &s.program));
        let new: Vec<PathBuf> = (programs.flatten())
            .filter(|p| !self.cards.contains_key(*p))
            .cloned()
            .collect();
        for program in new {
            self.cards.insert(program.clone(), Card::default());
            cx.spawn(async move |this, cx| {
                let path = program.clone();
                let found = cx.background_spawn(async move {
                    let icon = platform::file_icon(&path, 64);
                    (platform::known_app_name(&path), icon)
                });
                let (name, icon) = found.await;
                let icon = icon.and_then(paw_ui::render_image);
                let _ = this.update(cx, |this, cx| {
                    let name = name.map(SharedString::from);
                    this.cards.insert(program, Card { name, icon });
                    cx.notify();
                });
            })
            .detach();
        }
        self.log.add(report, SystemTime::now());
        cx.notify();
        self.fade(cx);
    }

    /// The pills fade when it is over.
    fn fade(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.fading, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut before = usize::MAX;
            while before > 0 {
                cx.background_executor().timer(LOOK).await;
                let count = this.update(cx, |this, cx| {
                    let now = SystemTime::now();
                    let entries = this.log.entries().iter();
                    let count = entries.filter(|e| e.is_now(now)).count();
                    if count != before {
                        cx.notify();
                    }
                    this.fading = count > 0;
                    count
                });
                before = count.unwrap_or(0);
            }
        })
        .detach();
    }

    fn card(&self, program: Option<&PathBuf>) -> Card {
        program
            .and_then(|p| self.cards.get(p))
            .cloned()
            .unwrap_or_default()
    }

    /// The app behind it: a tool's (`xdotool`) is the one that ran it.
    fn icon(&self, who: &Party) -> Option<Arc<RenderImage>> {
        let programs = std::iter::once(&who.program);
        let mut programs = programs.chain(who.from.iter().map(|s| &s.program));
        programs.find_map(|p| self.card(p.as_ref()).icon)
    }

    fn name(&self, who: &Party) -> SharedString {
        if who.name.is_empty() {
            return "Unknown program".into();
        }
        self.called(&who.name, who.program.as_ref())
    }

    /// A program's app's name; a script's own, not its interpreter's.
    fn called(&self, name: &str, program: Option<&PathBuf>) -> SharedString {
        let itself = program.is_some_and(|p| p.file_stem().is_some_and(|s| *s == *name));
        let app = self.card(program).name.filter(|_| itself);
        app.unwrap_or_else(|| name.to_string().into())
    }

    /// "Claude, Konsole": who started it.
    fn starters(&self, who: &Party) -> Option<String> {
        let mut names: Vec<SharedString> = Vec::new();
        let own = self.name(who);
        for starter in &who.from {
            let name = self.called(&starter.name, starter.program.as_ref());
            if name != own && !names.contains(&name) {
                names.push(name);
            }
        }
        names.truncate(2);
        (!names.is_empty()).then(|| names.join(", "))
    }
}

fn color(kind: Kind) -> Hsla {
    match kind {
        Kind::Sees => rgb(0x9b51e0).into(),
        Kind::Hears => rgb(0xf2801f).into(),
        Kind::Acts => rgb(0xe5484d).into(),
        Kind::Camera => rgb(0x2a9d5c).into(),
        Kind::Microphone => rgb(0x2f7de1).into(),
    }
}

fn glyph(kind: Kind) -> &'static str {
    paw_ui::status_icon(match kind {
        Kind::Sees => "eye",
        Kind::Hears => "keyboard",
        Kind::Acts => "pointer",
        Kind::Camera => "camera",
        Kind::Microphone => "microphone",
    })
}

/// What was done, and to whom.
fn deed_text(report: &Report) -> String {
    let (all, app) = match report.deed {
        Deed::Look => ("Looks at the whole screen", "Looks at"),
        Deed::Read => ("Reads what is in windows", "Reads the contents of"),
        Deed::Listen => ("Follows what you type everywhere", "Follows keys typed in"),
        Deed::Clipboard => ("Reads the clipboard", "Reads the clipboard of"),
        Deed::Type => ("Types and presses keys", "Types into"),
        Deed::Click => ("Clicks and moves the pointer", "Clicks in"),
        Deed::Manage => ("Manages windows", "Manages the window of"),
        Deed::Camera => ("Uses the camera", "Uses the camera of"),
        Deed::Microphone => ("Uses the microphone", "Uses the microphone of"),
    };
    match &report.whom {
        Whom::Everything => all.into(),
        Whom::App { name, .. } if name.is_empty() => format!("{app} another app"),
        Whom::App { name, .. } => format!("{app} {name}"),
    }
}

/// When it was, for the panel.
fn time_text(entry: &Entry, is_now: bool) -> String {
    let text = crate::center::when_text(entry.last);
    match text.as_str() {
        "now" if !is_now => "just now".into(),
        _ => text,
    }
}

/// The pills for the menu bar; none while nothing was seen. In colour while
/// it happens, or just did; then as quiet as the other icons, which are
/// drawn in `text`.
pub fn pills(place: usize, text: Hsla, cx: &App) -> Option<AnyElement> {
    let monitor = monitor(cx)?;
    let monitor = monitor.read(cx);
    let latest = monitor.log.latest(SystemTime::now());
    if latest.is_empty() {
        return None;
    }
    thread_local! {
        /// Where the pills of each desktop are.
        static PLACES: RefCell<HashMap<usize, std::rc::Rc<Cell<Bounds<Pixels>>>>> =
            RefCell::default();
    }
    let bounds = PLACES.with_borrow_mut(|all| all.entry(place).or_default().clone());
    let mut row = div()
        .relative()
        .h_full()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(5.))
        .child({
            let bounds = bounds.clone();
            canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                .absolute()
                .size_full()
        });
    for (kind, entry, bright) in latest {
        let ink = if bright {
            gpui::white()
        } else {
            text.opacity(0.55)
        };
        let ground = if bright {
            color(kind)
        } else {
            text.opacity(0.08)
        };
        let icon = monitor.icon(&entry.report.who);
        let (over, click) = (bounds.clone(), bounds.clone());
        row = row.child(
            div()
                .id(("activity", kind as usize))
                .h(px(18.))
                .w(px(44.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .bg(ground)
                .when(!bright, |d| d.hover(|s| s.bg(text.opacity(0.16))))
                .child(svg().path(glyph(kind)).size(px(13.)).text_color(ink))
                .child(match icon {
                    Some(icon) => img(icon)
                        .size(px(14.))
                        .when(!bright, |i| i.opacity(0.55))
                        .into_any_element(),
                    None => svg()
                        .path(paw_ui::status_icon("sparkle"))
                        .size(px(12.))
                        .text_color(ink)
                        .into_any_element(),
                })
                .on_hover(move |hovered: &bool, _, cx| hover(*hovered, over.get(), cx))
                .on_click(move |_, _, cx| {
                    crate::menu::close_all(cx);
                    toggle(click.get(), cx);
                }),
        );
    }
    Some(row.into_any_element())
}

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<Panel>>> = const { RefCell::new(None) };
    /// When the panel last closed by losing focus: a click on a pill that
    /// took the focus away should not open it again at once.
    static CLOSED_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The pointer is on a pill.
    static ON_PILL: Cell<bool> = const { Cell::new(false) };
    /// Opened by a click: it stays when the pointer leaves.
    static STAYS: Cell<bool> = const { Cell::new(false) };
}

fn is_open(cx: &mut App) -> bool {
    let handle = OPEN.with(|o| *o.borrow());
    handle.is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok())
}

fn close(cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take()) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Resting on a pill opens the panel; leaving both closes it again.
fn hover(on: bool, anchor: Bounds<Pixels>, cx: &mut App) {
    ON_PILL.set(on);
    if !on {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(REST).await;
        let opened = cx.update(|cx| {
            let rests = ON_PILL.get() && !is_open(cx);
            if rests {
                STAYS.set(false);
                open(anchor, cx);
            }
            rests
        });
        // Nobody says when the pointer goes from one window to another's.
        let mut away = 0;
        while opened && away < 2 {
            let tick = Duration::from_millis(200);
            cx.background_executor().timer(tick).await;
            let there = cx.update(|cx| {
                let handle = OPEN.with(|o| *o.borrow());
                // Not open yet, closed already, or to stay.
                let Some(handle) = handle.filter(|_| !STAYS.get()) else {
                    return true;
                };
                let over = |_: &mut Panel, window: &mut Window, _: &mut Context<Panel>| {
                    is_pointer_in(&[anchor, window.bounds()], window.scale_factor())
                };
                handle.update(cx, over).unwrap_or(false)
            });
            away = if there { 0 } else { away + 1 };
            if STAYS.get() {
                return;
            }
        }
        if opened {
            cx.update(close);
        }
    })
    .detach();
}

/// Whether the pointer is in one of these, or just beside.
fn is_pointer_in(places: &[Bounds<Pixels>], scale: f32) -> bool {
    let Some((x, y)) = platform::cursor_position() else {
        return true;
    };
    let at = point(px(x as f32 / scale), px(y as f32 / scale));
    places.iter().any(|b| b.dilate(px(4.)).contains(&at))
}

/// A click on a pill: the panel stays open, or closes.
fn toggle(anchor: Bounds<Pixels>, cx: &mut App) {
    if is_open(cx) {
        // Opened by resting there: now it is to stay.
        if !STAYS.replace(true) {
            return;
        }
        close(cx);
        return;
    }
    let just = CLOSED_AT.get();
    if just.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
        return;
    }
    STAYS.set(true);
    open(anchor, cx);
}

fn height_for(count: usize, max: f32) -> f32 {
    let body = match count {
        0 => EMPTY,
        count => count as f32 * (ROW + GAP) - GAP,
    };
    (HEADER + body + PAD).min(max)
}

fn open(anchor: Bounds<Pixels>, cx: &mut App) {
    let Some(monitor) = monitor(cx) else { return };
    let Some(display) = crate::screens::at(anchor.center(), cx) else {
        return;
    };
    let screen = display.bounds();
    let top = anchor.origin.y + anchor.size.height + px(3.);
    let max = f32::from(screen.origin.y + screen.size.height - top) - 90.;
    let height = height_for(monitor.read(cx).log.entries().len(), max);
    let right = screen.origin.x + screen.size.width - px(8.);
    let x = anchor.origin.x.min(right - px(WIDTH));
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(x, top),
                size: size(px(WIDTH), px(height)),
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: display.panel(ShellRole::Menu, point(x, top)),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            cx.new(|cx| Panel::new(monitor, max, window, cx))
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("activity panel: {err:#}"),
    })
    .detach();
}

struct Panel {
    monitor: Entity<Monitor>,
    focus: FocusHandle,
}

impl Panel {
    fn new(
        monitor: Entity<Monitor>,
        max: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |_, window, _| {
            if !window.is_window_active() {
                CLOSED_AT.set(Some(Instant::now()));
                window.remove_window();
            }
        })
        .detach();
        cx.observe_in(&monitor, window, move |_, monitor, window, cx| {
            let height = height_for(monitor.read(cx).log.entries().len(), max);
            window.resize(size(px(WIDTH), px(height)));
            cx.notify();
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Panel { monitor, focus }
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::menu::colors(crate::theme::appearance(window));
        let card_bg = c.separator.opacity(0.45);
        let monitor = self.monitor.read(cx);
        let entries = monitor.log.entries().to_vec();

        let header = div()
            .h(px(HEADER))
            .flex_none()
            .px(px(PAD + 4.))
            .flex()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("App Activity"),
            )
            .when(!entries.is_empty(), |d| {
                d.child(
                    div()
                        .id("clear-activity")
                        .px(px(9.))
                        .py(px(3.))
                        .rounded_full()
                        .text_size(px(12.))
                        .text_color(c.dim)
                        .bg(card_bg)
                        .hover(|s| s.text_color(c.text))
                        .child("Clear")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.monitor.update(cx, |monitor, cx| {
                                monitor.log.clear();
                                cx.notify();
                            });
                            window.remove_window();
                        })),
                )
            });

        let mut list = div()
            .id("activity-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(PAD))
            .pb(px(PAD))
            .flex()
            .flex_col()
            .gap(px(GAP));
        if entries.is_empty() {
            list = list.child(
                div()
                    .h(px(EMPTY))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(c.dim)
                    .child("No App Activity"),
            );
        }
        let now = SystemTime::now();
        for entry in &entries {
            let is_now = entry.is_now(now);
            let report = &entry.report;
            let kind = report.deed.kind();
            let mut about = format!("via {}", report.way.label());
            if let Some(from) = monitor.starters(&report.who) {
                about = format!("started by {from} · {about}");
            }
            // The two whose name is not to be had on Windows.
            if cfg!(windows) && report.who.pid == 0 && report.who.name.is_empty() {
                about = format!("run as administrator, or gone already · {about}");
            }
            if entry.count > 1 {
                about = format!("{}× · {about}", entry.count);
            }
            list = list.child(
                div()
                    .h(px(ROW))
                    .flex_none()
                    .rounded(px(12.))
                    .bg(card_bg)
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(11.))
                    .child(
                        div()
                            .size(px(30.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(match monitor.icon(&report.who) {
                                Some(icon) => img(icon).size(px(30.)).into_any_element(),
                                None => svg()
                                    .path(paw_ui::status_icon("sparkle"))
                                    .size(px(20.))
                                    .text_color(c.dim)
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(6.))
                                    .text_size(px(13.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(monitor.name(&report.who)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.))
                                            .text_color(c.dim)
                                            .child(time_text(entry, is_now)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .text_size(px(12.))
                                    .child(
                                        svg()
                                            .path(glyph(kind))
                                            .size(px(12.))
                                            .flex_none()
                                            .text_color(if is_now { color(kind) } else { c.dim }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .child(deed_text(report)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(c.dim)
                                    .truncate()
                                    .child(about),
                            ),
                    ),
            );
        }

        div()
            .id("activity-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .size_full()
            .relative()
            .overflow_hidden()
            .rounded(px(12.))
            .font_family(ui_font())
            .text_color(c.text)
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::MENU_GLASS,
            ))
            .child(div().absolute().size_full().bg(c.background))
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(list),
            )
    }
}
