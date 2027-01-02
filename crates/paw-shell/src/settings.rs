//! PawShell Settings: the everyday part of config.toml in a small window,
//! after macOS' System Settings. A sidebar of sections; each section a few
//! rounded groups of rows: a switch, a segmented choice or a stepper.
//! Changes are saved and take effect at once (a few after a restart, which
//! the window offers). The rest of the settings, and comments, stay in the
//! file: "Edit config.toml…" at the bottom of the sidebar, or the paw
//! menu's item with Alt held.
//!
//! An ordinary window of the platform's: its own title bar, moved,
//! minimised and closed the system's way; one at a time.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, ElementId, Entity, FocusHandle,
    FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement, Styled, TitlebarOptions,
    Window, WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowHandle, WindowKind, WindowOptions, div, hsla, img, point, prelude::FluentBuilder, px,
    size, svg,
};
use paw_core::config::{Config, HomeDesktop, SessionKind, Toggle, XServer};
use paw_core::shortcuts::{self, Action, Chord, Key, Profile};
use paw_core::tiles::{self, Place, Zone};
use paw_core::{WallpaperFit, WallpaperMode};

use crate::control::{DND_KEY, FILES_KEY};
use crate::desktop::{BATTERY_KEY, KEYBOARD_KEY, VOLUME_KEY};
use crate::platform;
use crate::scrollbar::Scrollbar;
use crate::state::{GroupIcon, ShellState};
use crate::theme::ui_font;

const WIDTH: f32 = 700.;
const HEIGHT: f32 = 500.;
const SIDEBAR: f32 = 210.;
const ROW: f32 = 40.;
/// Beside the groups of a page.
const PAD: f32 = 16.;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<SettingsView>>> = const { RefCell::new(None) };
}

const TITLE: &str = "PawShell Settings";

/// Opens the Settings window, or brings it to the front if it is open.
pub fn show(state: Entity<ShellState>, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| *o.borrow())
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    open(Section::MenuBar, state, cx);
}

/// Opens it at a section named by its title ("dock", "sign-in"; for
/// development).
pub fn open_at(name: &str, state: Entity<ShellState>, cx: &mut App) {
    let section = Section::named(name).unwrap_or(Section::MenuBar);
    open(section, state, cx);
}

/// Shows a section ("dock"), in the open window or a new one.
pub fn show_at(name: &str, state: Entity<ShellState>, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| *o.borrow())
        && let Some(section) = Section::named(name)
        && handle
            .update(cx, |view, window, cx| {
                view.section = section;
                cx.notify();
                window.activate_window();
            })
            .is_ok()
    {
        return;
    }
    open_at(name, state, cx);
}

/// A combination pressed while a shortcut was being set.
pub fn recorded(chord: Chord, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| *o.borrow()) {
        let _ = handle.update(cx, |view, _, cx| view.recorded(chord, cx));
    }
}

fn open(section: Section, state: Entity<ShellState>, cx: &mut App) {
    let Some(display) = crate::screens::here(cx) else {
        return;
    };
    let screen = display.bounds();
    let panel = size(px(WIDTH), px(HEIGHT).min(screen.size.height - px(120.)));
    let origin = point(
        screen.origin.x + (screen.size.width - panel.width) / 2.,
        screen.origin.y + (screen.size.height - panel.height) * 0.4,
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: panel,
            })),
            titlebar: Some(TitlebarOptions {
                title: Some(TITLE.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: false,
            is_minimizable: true,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Opaque,
            // The title bar is the system's (the window manager's on X11).
            window_decorations: Some(WindowDecorations::Server),
            window_min_size: Some(size(px(560.), px(360.))),
            app_id: Some("pawshell-settings".into()),
            ..Default::default()
        },
        move |window, cx| {
            platform::set_window_icon(
                platform::native_handle(window),
                window.scale_factor(),
                paw_ui::settings_icon,
            );
            platform::mark_app_window(platform::native_handle(window));
            window.activate_window();
            cx.new(|cx| {
                let mut view = SettingsView::new(state, window, cx);
                view.section = section;
                view
            })
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Settings window: {err:#}"),
    })
    .detach();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    MenuBar,
    Tray,
    Dock,
    Desktop,
    Keyboard,
    Session,
    Windows,
    X11,
}

impl Section {
    /// The sections that mean something on this platform. Signing in
    /// (pawsession), hosting Windows' own parts, and X11 as a guest (an X
    /// server next to Windows) are Windows'. On Linux and the BSDs X11 is
    /// what the shell runs on: its section has only PawShell's own server.
    fn all() -> Vec<Section> {
        let mut all = vec![
            Section::MenuBar,
            Section::Tray,
            Section::Dock,
            Section::Desktop,
            Section::Keyboard,
        ];
        if cfg!(windows) {
            all.extend([Section::Session, Section::Windows]);
        }
        all.push(Section::X11);
        all
    }

    /// By its title, spaces as dashes ("menu-bar", "sign-in").
    fn named(name: &str) -> Option<Section> {
        Section::all()
            .into_iter()
            .find(|s| s.title().replace(' ', "-").eq_ignore_ascii_case(name))
    }

    fn title(self) -> &'static str {
        match self {
            Section::MenuBar => "Menu Bar",
            Section::Tray => "Tray",
            Section::Dock => "Dock",
            Section::Desktop => "Desktop",
            Section::Keyboard => "Keyboard",
            Section::Session => "Sign-in",
            Section::Windows => "Windows",
            Section::X11 => "X11",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::MenuBar => "menubar",
            Section::Tray => "tray",
            Section::Dock => "dock",
            Section::Desktop => "picture",
            Section::Keyboard => "keyboard",
            Section::Session => "person",
            Section::Windows => "windows",
            Section::X11 => "x11",
        }
    }

    /// The colour of the icon's tile.
    fn color(self) -> Hsla {
        match self {
            Section::MenuBar => hsla(211. / 360., 0.95, 0.53, 1.),
            Section::Tray => hsla(290. / 360., 0.55, 0.55, 1.),
            Section::Dock => hsla(250. / 360., 0.55, 0.58, 1.),
            Section::Desktop => hsla(190. / 360., 0.80, 0.45, 1.),
            Section::Keyboard => hsla(330. / 360., 0.60, 0.55, 1.),
            Section::Session => hsla(140. / 360., 0.55, 0.45, 1.),
            Section::Windows => hsla(205. / 360., 0.85, 0.45, 1.),
            Section::X11 => hsla(25. / 360., 0.90, 0.55, 1.),
        }
    }
}

pub struct SettingsView {
    state: Entity<ShellState>,
    focus: FocusHandle,
    section: Section,
    /// What is on disk, as last read or saved.
    config: Config,
    /// The file could not be understood: nothing is saved over it.
    broken: Option<String>,
    /// Something was changed that only a restart applies.
    restart: bool,
    /// The shortcut being set: the next combination is for it.
    recording: Option<Action>,
    scrollbar: Entity<Scrollbar>,
    /// The section last drawn: another one starts from its top.
    drawn: Section,
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        if self.recording.is_some() {
            platform::record_shortcut(false);
        }
    }
}

impl SettingsView {
    fn new(state: Entity<ShellState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Back in front: the file may have been edited meanwhile.
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.reread(cx);
            } else {
                view.record(None, cx);
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // The wallpaper's choices show once its file is read.
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        if let Some(widgets) = crate::widgets::widgets(cx) {
            cx.observe(&widgets, |_, _, cx| cx.notify()).detach();
        }
        let (config, broken) = match Config::load() {
            Ok(config) => (config, None),
            Err(err) => {
                log::warn!("settings: {err:#}");
                (state.read(cx).config.clone(), Some(format!("{err:#}")))
            }
        };
        SettingsView {
            state,
            focus,
            section: Section::MenuBar,
            config,
            broken,
            restart: false,
            recording: None,
            scrollbar: Scrollbar::new(PAD, cx),
            drawn: Section::MenuBar,
        }
    }

    fn reread(&mut self, cx: &mut Context<Self>) {
        match Config::load() {
            Ok(config) => {
                self.config = config;
                self.broken = None;
            }
            Err(err) => self.broken = Some(format!("{err:#}")),
        }
        cx.notify();
    }

    /// Asks for a picture and makes it the wallpaper.
    fn choose_wallpaper(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.change(|c| c.desktop.wallpaper = Some(path), false, cx);
            });
        })
        .detach();
    }

    /// Changes a setting: on disk first (re-read, so edits made to the file
    /// meanwhile stay), then in the running shell.
    fn change(&mut self, edit: impl FnOnce(&mut Config), restart: bool, cx: &mut Context<Self>) {
        if self.broken.is_some() {
            return;
        }
        let mut config = match Config::load() {
            Ok(config) => config,
            Err(err) => {
                self.broken = Some(format!("{err:#}"));
                cx.notify();
                return;
            }
        };
        edit(&mut config);
        if let Err(err) = config.save() {
            log::error!("settings: {err:#}");
            return;
        }
        self.config = config.clone();
        self.restart |= restart;
        self.state
            .update(cx, |state, cx| state.set_config(config, cx));
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.recording.is_some() {
            if let Some(chord) = chord_of(event) {
                self.recorded(chord, cx);
            }
            return;
        }
        let sections = Section::all();
        let at = sections
            .iter()
            .position(|s| *s == self.section)
            .unwrap_or(0);
        match event.keystroke.key.as_str() {
            "up" if at > 0 => self.section = sections[at - 1],
            "down" if at + 1 < sections.len() => self.section = sections[at + 1],
            _ => return,
        }
        cx.notify();
    }
}

/// What was pressed, as GPUI tells it: where the keyboard's watch does not.
fn chord_of(event: &KeyDownEvent) -> Option<Chord> {
    let held = event.keystroke.modifiers;
    let key: Key = event.keystroke.key.parse().ok()?;
    Some(Chord {
        sup: held.platform,
        ctrl: held.control,
        alt: held.alt,
        shift: held.shift,
        key,
    })
}

impl SettingsView {
    /// Waits for a combination for `action`, or for none any more.
    fn record(&mut self, action: Option<Action>, cx: &mut Context<Self>) {
        if self.recording != action {
            self.recording = action;
            platform::record_shortcut(action.is_some());
            cx.notify();
        }
    }

    fn recorded(&mut self, chord: Chord, cx: &mut Context<Self>) {
        let Some(action) = self.recording else {
            return;
        };
        let chosen = match chord.key {
            _ if chord.is_shortcut() => Some(chord),
            Key::Backspace | Key::Delete => None,
            Key::Esc => return self.record(None, cx),
            // A key alone is for typing: another one is waited for.
            _ => return platform::record_shortcut(true),
        };
        self.record(None, cx);
        // Windows locks the screen by it, whatever is set.
        if cfg!(windows) && chord.to_string() == "Super+L" {
            return;
        }
        self.change(|c| c.shortcuts.set(action, chosen), false, cx);
    }

    fn keyboard(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = &self.config.shortcuts;
        let sup = shortcuts::SUPER;
        let mut rows = vec![row(
            p,
            format!("Shortcuts with Super ({sup})"),
            Some(format!("{sup} copies, closes, quits and switches windows").into()),
            self.segmented(
                p,
                "shortcuts-profile",
                vec![("On", Profile::Super), ("Off", Profile::Off)],
                c.profile,
                |c, v| c.shortcuts.profile = v,
                false,
                cx,
            ),
        )];
        if c.profile != Profile::Off {
            rows.push(row(
                p,
                "Send the others to the app",
                Some(format!("{sup}S saves and {sup}T opens a tab, as with Ctrl").into()),
                self.switch(
                    p,
                    "shortcuts-rest",
                    c.rest_to_app,
                    |c, v| c.shortcuts.rest_to_app = v,
                    false,
                    cx,
                ),
            ));
        }
        let mut page = vec![group(p, rows)];
        if !platform::shortcuts_work() {
            page.push(footnote(
                p,
                "They work when PawShell is the shell; next to Explorer the key is Explorer's.",
            ));
        }
        if c.profile == Profile::Off {
            return page;
        }
        for part in shortcuts::Group::ALL {
            page.push(
                div()
                    .px(px(12.))
                    .mb(px(-8.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(part.title())
                    .into_any_element(),
            );
            let entries = shortcuts::ENTRIES.iter().filter(|e| e.group == part);
            let rows = entries.map(|e| row(p, e.label, None, self.shortcut(p, e.action, cx)));
            page.push(group(p, rows.collect()));
        }
        if !c.keys.is_empty() {
            page.push(
                div()
                    .flex()
                    .child(
                        button(p, "shortcuts-defaults", "Restore Defaults").on_click(cx.listener(
                            |view, _: &ClickEvent, _, cx| {
                                view.record(None, cx);
                                view.change(|c| c.shortcuts.keys.clear(), false, cx);
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
        page.push(footnote(
            p,
            if cfg!(windows) {
                "Click a shortcut and press another; Backspace takes it off, Esc leaves it. \
                 Windows' own shortcuts (Win with the arrows, Space, L…) work beside these."
            } else {
                "Click a shortcut and press another; Backspace takes it off, Esc leaves it. \
                 The window manager's own shortcuts come first."
            },
        ));
        page
    }

    /// An action's combination: a click waits for another.
    fn shortcut(&self, p: &Palette, action: Action, cx: &mut Context<Self>) -> AnyElement {
        let c = &self.config.shortcuts;
        let id = action.entry().id;
        let recording = self.recording == Some(action);
        let chord = c.chord(action);
        let text = match chord {
            _ if recording => "Press the keys…".into(),
            Some(chord) => chord.symbols(),
            None => "None".into(),
        };
        let mut control = div().flex().items_center().gap(px(6.));
        if c.is_changed(action) && !recording {
            control = control.child(button(p, (id, 1usize), "Reset").on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    view.record(None, cx);
                    view.change(|c| c.shortcuts.reset(action), false, cx);
                },
            )));
        }
        control
            .child(
                div()
                    .id((id, 0usize))
                    .min_w(px(64.))
                    .h(px(24.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .bg(if recording { p.accent } else { p.well })
                    .text_size(px(13.))
                    .when(recording, |d| d.text_color(gpui::white()))
                    .when(!recording && chord.is_none(), |d| d.text_color(p.dim))
                    .cursor_pointer()
                    .when(!recording, |d| d.hover(|s| s.bg(p.chosen)))
                    .child(text)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        let next = (view.recording != Some(action)).then_some(action);
                        view.record(None, cx);
                        view.record(next, cx);
                    })),
            )
            .into_any_element()
    }
}

/// Colours of the window.
pub(crate) struct Palette {
    pub(crate) text: Hsla,
    pub(crate) dim: Hsla,
    pub(crate) background: Hsla,
    pub(crate) sidebar: Hsla,
    pub(crate) group: Hsla,
    pub(crate) separator: Hsla,
    /// Track of switches that are off, segmented controls' background.
    pub(crate) well: Hsla,
    /// The chosen segment.
    pub(crate) chosen: Hsla,
    pub(crate) hover: Hsla,
    pub(crate) accent: Hsla,
}

pub(crate) fn palette(appearance: WindowAppearance) -> Palette {
    let menu = crate::menu::colors(appearance);
    let dark = matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    if dark {
        Palette {
            text: menu.text,
            dim: hsla(0., 0., 1., 0.5),
            background: hsla(240. / 360., 0.03, 0.12, 1.),
            sidebar: hsla(240. / 360., 0.03, 0.15, 1.),
            group: hsla(0., 0., 1., 0.06),
            separator: hsla(0., 0., 1., 0.08),
            well: hsla(0., 0., 1., 0.12),
            chosen: hsla(0., 0., 1., 0.24),
            hover: hsla(0., 0., 1., 0.07),
            accent: menu.accent,
        }
    } else {
        Palette {
            text: menu.text,
            dim: hsla(0., 0., 0.08, 0.5),
            background: hsla(0., 0., 0.955, 1.),
            sidebar: hsla(0., 0., 0.925, 1.),
            group: hsla(0., 0., 1., 0.75),
            separator: hsla(0., 0., 0., 0.07),
            well: hsla(0., 0., 0., 0.08),
            chosen: hsla(0., 0., 1., 1.),
            hover: hsla(0., 0., 0., 0.05),
            accent: menu.accent,
        }
    }
}

/// One line of a group: the setting's name (and a note under it) on the
/// left, its control on the right.
fn row(
    p: &Palette,
    label: impl Into<SharedString>,
    note: Option<SharedString>,
    control: AnyElement,
) -> AnyElement {
    div()
        .min_h(px(ROW))
        .px(px(12.))
        .py(px(6.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(div().text_size(px(13.)).child(label.into()))
                .children(note.map(|n| div().text_size(px(11.)).text_color(p.dim).child(n))),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// Rows on one rounded plate, hairlines between them.
fn group(p: &Palette, rows: Vec<AnyElement>) -> AnyElement {
    let count = rows.len();
    let mut plate = div().rounded(px(10.)).bg(p.group).flex().flex_col();
    for (i, row) in rows.into_iter().enumerate() {
        plate = plate.child(row);
        if i + 1 < count {
            plate = plate.child(div().mx(px(12.)).h(px(1.)).bg(p.separator));
        }
    }
    plate.into_any_element()
}

/// A few words under a group.
fn footnote(p: &Palette, text: &'static str) -> AnyElement {
    div()
        .px(px(12.))
        .mt(px(-6.))
        .text_size(px(11.))
        .text_color(p.dim)
        .child(text)
        .into_any_element()
}

impl SettingsView {
    /// Desktop: the widgets kept (how each does, started or removed here)
    /// and those that can be added.
    fn widgets_groups(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use crate::widgets::{self, Status};
        let Some(entity) = widgets::widgets(cx) else {
            return Vec::new();
        };
        let mut page = Vec::new();
        let kept = entity.read(cx).kept();
        if !kept.is_empty() {
            let rows = kept
                .into_iter()
                .enumerate()
                .map(|(i, (id, name, status))| {
                    let note = match status {
                        Status::Up => "Running",
                        Status::Starting => "Starting…",
                        Status::Waiting => "Not running; started again soon",
                        Status::Failed => "Stopped: it kept ending",
                        Status::Off => "Not running; not opened at login",
                    };
                    let mut control = div().flex().gap(px(6.));
                    if matches!(status, Status::Failed | Status::Off | Status::Waiting) {
                        let (entity, id) = (entity.clone(), id.clone());
                        control =
                            control.child(button(p, ("widget-start", i as u64), "Start").on_click(
                                move |_, _, cx| entity.update(cx, |w, cx| w.retry(&id, cx)),
                            ));
                    }
                    let entity = entity.clone();
                    control = control
                        .child(button(p, ("widget-remove", i as u64), "Remove").on_click(
                            move |_, _, cx| entity.update(cx, |w, cx| w.remove(&id, cx)),
                        ));
                    row(p, name, Some(note.into()), control.into_any_element())
                })
                .collect();
            page.push(group(p, rows));
        }
        let catalog = widgets::catalog();
        if !catalog.is_empty() {
            let rows = catalog
                .into_iter()
                .enumerate()
                .map(|(i, (built_in, command))| {
                    let entity = entity.clone();
                    row(
                        p,
                        built_in.title,
                        Some(built_in.about.into()),
                        button(p, ("widget-add", i as u64), "Add")
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |w, cx| w.add(command.clone(), cx))
                            })
                            .into_any_element(),
                    )
                })
                .collect();
            let mut rows: Vec<AnyElement> = rows;
            rows.push(row(
                p,
                "Other dockapps",
                Some(
                    "Window Maker's dockapps run here too: started from anywhere with DISPLAY \
                     set, they appear on the desktop and are kept"
                        .into(),
                ),
                button(p, "dockapps-directory", "Browse…")
                    .on_click(|_, _, _| {
                        platform::open_path(std::path::Path::new(widgets::DOCKAPPS_DIRECTORY))
                    })
                    .into_any_element(),
            ));
            page.push(group(p, rows));
            page.push(footnote(
                p,
                "Widgets go on the left of the desktop. Drag one to move it: near an edge it \
                 joins that edge's column, in the dock it stays there, elsewhere it stays \
                 where it is put. Drag it to the Trash to remove it.",
            ));
        }
        page
    }
}

fn button(p: &Palette, id: impl Into<ElementId>, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(10.))
        .h(px(24.))
        .flex()
        .items_center()
        .rounded(px(6.))
        .bg(p.well)
        .text_size(px(12.))
        .cursor_pointer()
        .hover(|s| s.bg(p.chosen))
        .child(label)
}

/// The look of an on/off switch.
fn switch_track(p: &Palette, id: impl Into<ElementId>, on: bool) -> gpui::Stateful<gpui::Div> {
    const W: f32 = 34.;
    const H: f32 = 20.;
    const KNOB: f32 = 16.;
    div()
        .id(id)
        .w(px(W))
        .h(px(H))
        .rounded_full()
        .relative()
        .cursor_pointer()
        .bg(if on { p.accent } else { p.well })
        .child(
            div()
                .absolute()
                .top(px((H - KNOB) / 2.))
                .left(px(if on { W - KNOB - 2. } else { 2. }))
                .size(px(KNOB))
                .rounded_full()
                .bg(gpui::white())
                .shadow_sm(),
        )
}

/// The name of the rows below.
fn heading(p: &Palette, text: impl Into<SharedString>) -> AnyElement {
    div()
        .px(px(12.))
        .mb(px(-8.))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.dim)
        .child(text.into())
        .into_any_element()
}

/// A status item in Tray, carried to another place in its list.
#[derive(Clone)]
struct DraggedRow {
    list: Place,
    tile: String,
    name: SharedString,
    colors: (Hsla, Hsla),
}

impl Render for DraggedRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.))
            .py(px(4.))
            .rounded(px(6.))
            .bg(self.colors.0)
            .text_color(self.colors.1)
            .font_family(ui_font())
            .text_size(px(13.))
            .shadow_md()
            .child(self.name.clone())
    }
}

/// Tray: where the status items are, in their order, and what is kept from
/// starting. All of it can be done by dragging them in the menu bar too.
impl SettingsView {
    /// The tiles of a list in its order, those not running too.
    fn tray_tiles(&self, list: &Place, cx: &App) -> Vec<String> {
        let state = self.state.read(cx);
        let menubar = &state.config.menubar;
        let mut keys: Vec<String> = Vec::new();
        let live = state.tray.iter().map(|t| t.key.to_string());
        keys.extend(live.filter(|k| menubar.place(k) == *list));
        match list {
            Place::MenuBar => {
                keys.extend(menubar.groups.iter().map(|g| g.id.clone()));
                keys.extend(state.battery.is_some().then(|| BATTERY_KEY.into()));
                keys.extend([VOLUME_KEY.into(), KEYBOARD_KEY.into()]);
                keys.extend(menubar.status_order.iter().cloned());
                keys.retain(|k| {
                    menubar.place(k) == Place::MenuBar
                        && (k.starts_with("tray:")
                            || (k == BATTERY_KEY && state.battery.is_some())
                            || k == VOLUME_KEY
                            || k == KEYBOARD_KEY
                            || menubar.group(k).is_some())
                });
            }
            Place::ControlCenter => {
                keys.extend([DND_KEY.into(), KEYBOARD_KEY.into(), FILES_KEY.into()]);
                // Sound has its own place there, above the tiles.
                let kept = menubar.control_center.iter();
                let there = |k: &&String| *k != BATTERY_KEY || state.battery.is_some();
                keys.extend(kept.filter(|k| *k != VOLUME_KEY).filter(there).cloned());
            }
            Place::Group(id) => {
                keys.extend(
                    menubar
                        .group(id)
                        .map(|g| g.items.clone())
                        .unwrap_or_default(),
                );
            }
        }
        let mut found: Vec<String> = Vec::new();
        for key in keys {
            let tile = match list {
                Place::MenuBar => key,
                _ => menubar.tile_of(&key).to_string(),
            };
            if !found.contains(&tile) {
                found.push(tile);
            }
        }
        match list {
            Place::MenuBar => state.sort_status(&mut found, |k| k),
            _ => state.sort_tiles(&mut found, |k| k),
        }
        found
    }

    /// Puts a tile where the one at `to` is.
    fn move_tile(
        &mut self,
        list: &Place,
        tiles: &[String],
        from: usize,
        to: usize,
        cx: &mut Context<Self>,
    ) {
        if from == to || !self.can_save(cx) {
            return;
        }
        let (Some(key), Some(onto)) = (tiles.get(from), tiles.get(to)) else {
            return;
        };
        let after = from < to;
        self.state.update(cx, |state, cx| {
            if *list == Place::MenuBar {
                let before = tiles.get(to + usize::from(after)).map(String::as_str);
                state.move_status(key, before, tiles);
            } else {
                let zone = if after { Zone::After } else { Zone::Before };
                state.edit_items(|m| m.drop_tile(key, onto, zone, tiles), cx);
            }
            cx.notify();
        });
    }

    /// Reads the file again: with a mistake in it, nothing is written.
    fn can_save(&mut self, cx: &mut Context<Self>) -> bool {
        self.reread(cx);
        self.broken.is_none()
    }

    /// A status item's name, its icon and how it does.
    fn describe_item(
        &self,
        p: &Palette,
        key: &str,
        in_center: bool,
        cx: &App,
    ) -> (SharedString, Option<AnyElement>, Option<SharedString>) {
        let state = self.state.read(cx);
        let glyph = |path: &'static str| {
            let icon = svg().path(path).size(px(16.)).text_color(p.text);
            Some(icon.into_any_element())
        };
        let own = match key {
            BATTERY_KEY => Some(("Battery", "battery")),
            VOLUME_KEY => Some(("Sound", "volume-2")),
            KEYBOARD_KEY => Some(("Keyboard", "keyboard")),
            DND_KEY => Some(("Do Not Disturb", "moon")),
            FILES_KEY => Some(("Desktop Files", "desktopfiles")),
            _ => None,
        };
        if let Some((name, icon)) = own {
            return (name.into(), glyph(paw_ui::status_icon(icon)), None);
        }
        if let Some(group) = state.config.menubar.group(key) {
            let icon = match state.group_icon(group) {
                GroupIcon::Svg(path) => glyph(path),
                GroupIcon::Image(image) => Some(img(image).size(px(16.)).into_any_element()),
            };
            return (group.name.clone().into(), icon, Some("Group".into()));
        }
        let live = state.tray.iter().find(|t| t.key.as_ref() == key);
        let program = paw_core::tray::program_of(key);
        let name = crate::companions::title(key, cx)
            .or_else(|| live.map(|t| t.app.to_string()).filter(|a| !a.is_empty()))
            .or_else(|| {
                live.and_then(|t| t.tooltip.lines().next().map(str::to_owned))
                    .filter(|t| !t.is_empty())
            })
            .or_else(|| program.map(str::to_owned))
            .unwrap_or_else(|| key.strip_prefix("tray:").unwrap_or(key).to_string());
        let icon = live
            .and_then(|t| t.icon.clone())
            .map(|i| img(i).size(px(16.)).into_any_element());
        use crate::companions::Status;
        let status = crate::companions::companions(cx)
            .filter(|_| in_center)
            .map(|c| c.read(cx).status(key, cx));
        let mut note = match status {
            Some(Status::Starting) => "Starting…",
            Some(Status::Waiting) => "Not running; started again soon",
            Some(Status::Failed) => "Stopped: it kept ending",
            _ if live.is_some() => "Running",
            _ => "Not running",
        }
        .to_string();
        if cfg!(windows) && program.is_some_and(|p| state.program_blocked(p)) {
            note.push_str("; not opened at login");
        }
        (name.into(), icon, Some(note.into()))
    }

    /// What can be done to a status item: in Control Center, whether it
    /// starts with the shell; elsewhere, whether it may at login.
    fn item_control(
        &self,
        p: &Palette,
        key: &str,
        in_center: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if in_center {
            let companions = crate::companions::companions(cx)?;
            let on = companions.read(cx).autostarts(key)?;
            let id = SharedString::from(format!("autostart-{key}"));
            let key = key.to_string();
            let switch = switch_track(p, id, on).on_click(cx.listener(
                move |view, _: &ClickEvent, _, cx| {
                    if view.can_save(cx) {
                        companions.update(cx, |c, cx| c.set_autostart(&key, !on, cx));
                    }
                },
            ));
            return Some(switch.into_any_element());
        }
        // Only on Windows does the shell start programs at login.
        let program = paw_core::tray::program_of(key)
            .filter(|_| cfg!(windows))?
            .to_string();
        let blocked = self.state.read(cx).program_blocked(&program);
        let id = SharedString::from(format!("block-{key}"));
        let label = if blocked { "Allow" } else { "Block" };
        let control =
            button(p, id, label).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.block_program(&program, !blocked, cx)
            }));
        Some(control.into_any_element())
    }

    fn block_program(&mut self, program: &str, block: bool, cx: &mut Context<Self>) {
        if !self.can_save(cx) {
            return;
        }
        self.state.update(cx, |state, cx| {
            if block {
                state.block_tray_app(program, cx);
            } else {
                state.set_login_blocked(program, false, cx);
            }
        });
    }

    /// The items of one place, a row each; those of a stack move together.
    fn tray_list(&self, p: &Palette, list: Place, cx: &mut Context<Self>) -> AnyElement {
        let in_center = list == Place::ControlCenter;
        let tiles = Rc::new(self.tray_tiles(&list, cx));
        let mut rows = Vec::new();
        for (at, tile) in tiles.iter().enumerate() {
            let items = self.state.read(cx).config.menubar.on_tile(tile);
            let stacked = items.len() > 1;
            for key in items {
                let (name, icon, mut note) = self.describe_item(p, &key, in_center, cx);
                if stacked {
                    let running = note.map(|n| format!("{n}; ")).unwrap_or_default();
                    note = Some(format!("{running}shares a tile").into());
                }
                let control = self.item_control(p, &key, in_center, cx);
                let arrow =
                    |sign: &'static str, to: Option<usize>| {
                        let (list, tiles) = (list.clone(), tiles.clone());
                        div()
                            .id(SharedString::from(format!("{sign}{key}")))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .text_size(px(12.))
                            .text_color(p.dim)
                            .child(sign)
                            .map(|d| match to {
                                Some(to) => d.cursor_pointer().hover(|s| s.bg(p.chosen)).on_click(
                                    cx.listener(move |view, _: &ClickEvent, _, cx| {
                                        view.move_tile(&list, &tiles, at, to, cx)
                                    }),
                                ),
                                None => d.opacity(0.3),
                            })
                    };
                let up = arrow("↑", at.checked_sub(1));
                let down = arrow("↓", Some(at + 1).filter(|to| *to < tiles.len()));
                let dragged = DraggedRow {
                    list: list.clone(),
                    tile: tile.clone(),
                    name: name.clone(),
                    colors: (p.sidebar, p.text),
                };
                let accent = p.accent;
                let (over_list, over_tile) = (list.clone(), tile.clone());
                let (drop_list, drop_tiles) = (list.clone(), tiles.clone());
                rows.push(
                    div()
                        .id(SharedString::from(format!("item-{key}")))
                        .min_h(px(ROW))
                        .px(px(12.))
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(div().size(px(16.)).flex_none().children(icon))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_size(px(13.)).truncate().child(name))
                                .children(note.map(|n| {
                                    div()
                                        .text_size(px(11.))
                                        .text_color(p.dim)
                                        .truncate()
                                        .child(n)
                                })),
                        )
                        .children(control.map(|c| div().flex_none().child(c)))
                        .child(div().flex_none().flex().child(up).child(down))
                        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                        .drag_over::<DraggedRow>(move |style, dragged, _, _| {
                            if dragged.list == over_list && dragged.tile != over_tile {
                                style.bg(accent.opacity(0.25))
                            } else {
                                style
                            }
                        })
                        .on_drop(cx.listener(move |view, dragged: &DraggedRow, _, cx| {
                            if dragged.list != drop_list {
                                return;
                            }
                            if let Some(from) = drop_tiles.iter().position(|t| *t == dragged.tile) {
                                view.move_tile(&drop_list, &drop_tiles, from, at, cx);
                            }
                        }))
                        .into_any_element(),
                );
            }
        }
        group(p, rows)
    }

    fn tray_page(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (groups, blocked): (Vec<tiles::Group>, Vec<String>) = {
            let config = &self.state.read(cx).config;
            (
                config.menubar.groups.clone(),
                config.session.startup_blocked.clone(),
            )
        };
        let mut page = vec![
            heading(p, "Menu Bar"),
            self.tray_list(p, Place::MenuBar, cx),
            footnote(
                p,
                if cfg!(windows) {
                    "From left to right. Drag a row, or use its arrows, to move it. Block quits \
                     the app and keeps it from opening at login, as dragging its icon to the \
                     Trash does, or out of the menu bar with the Windows key held."
                } else {
                    "From left to right. Drag a row, or use its arrows, to move it."
                },
            ),
        ];
        for group in groups {
            page.push(heading(p, format!("Group “{}”", group.name)));
            page.push(self.tray_list(p, Place::Group(group.id), cx));
        }
        page.push(heading(p, "Control Center"));
        page.push(self.tray_list(p, Place::ControlCenter, cx));
        page.push(footnote(
            p,
            "Apps switched on here are started with PawShell and kept running.",
        ));
        if cfg!(windows) {
            page.push(heading(p, "Not Opened at Login"));
            let mut rows: Vec<AnyElement> = Vec::new();
            for program in blocked {
                let id = SharedString::from(format!("allow-{program}"));
                let name = program.clone();
                let allow = button(p, id, "Allow").on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| view.block_program(&program, false, cx),
                ));
                rows.push(row(p, name, None, allow.into_any_element()));
            }
            if rows.is_empty() {
                rows.push(row(
                    p,
                    "No apps are blocked",
                    None,
                    div().into_any_element(),
                ));
            }
            page.push(group(p, rows));
        }
        page
    }
}

impl SettingsView {
    /// An on/off switch.
    fn switch(
        &self,
        p: &Palette,
        id: &'static str,
        on: bool,
        set: fn(&mut Config, bool),
        restart: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        switch_track(p, id, on)
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.change(|c| set(c, !on), restart, cx);
            }))
            .into_any_element()
    }

    /// One of a few choices side by side. A value set in the file that
    /// is not among them shows as "Custom".
    #[allow(clippy::too_many_arguments)]
    fn segmented<L: Into<SharedString>, T: PartialEq + Clone + 'static>(
        &self,
        p: &Palette,
        id: &'static str,
        options: Vec<(L, T)>,
        current: T,
        set: fn(&mut Config, T),
        restart: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut options: Vec<(SharedString, T)> =
            options.into_iter().map(|(l, v)| (l.into(), v)).collect();
        if !options.iter().any(|(_, v)| *v == current) {
            options.push(("Custom".into(), current.clone()));
        }
        div()
            .flex()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(7.))
            .bg(p.well)
            .children(options.into_iter().enumerate().map(|(i, (label, value))| {
                let chosen = value == current;
                div()
                    .id((id, i))
                    .px(px(10.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .rounded(px(5.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(chosen, |d| {
                        d.bg(p.chosen).shadow_sm().font_weight(FontWeight::MEDIUM)
                    })
                    .when(!chosen, |d| d.hover(|s| s.bg(p.hover)))
                    .child(label)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        let value = value.clone();
                        view.change(|c| set(c, value), restart, cx);
                    }))
            }))
            .into_any_element()
    }

    /// − value +
    fn stepper(
        &self,
        p: &Palette,
        id: &'static str,
        shown: String,
        down: Option<fn(&mut Config)>,
        up: Option<fn(&mut Config)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let step = |n: usize, sign: &'static str, edit: Option<fn(&mut Config)>| {
            div()
                .id((id, n))
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .text_size(px(14.))
                .when_some(edit, |d, edit| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(p.chosen))
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            view.change(edit, false, cx);
                        }))
                })
                .when(edit.is_none(), |d| d.text_color(p.dim))
                .child(sign)
        };
        div()
            .flex()
            .items_center()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(7.))
            .bg(p.well)
            .child(step(0, "−", down))
            .child(
                div()
                    .min_w(px(44.))
                    .flex()
                    .justify_center()
                    .text_size(px(12.))
                    .child(shown),
            )
            .child(step(1, "+", up))
            .into_any_element()
    }

    fn sidebar(&self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let items = Section::all().into_iter().map(|section| {
            let chosen = section == self.section;
            div()
                .id(("section", section as usize))
                .h(px(30.))
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(px(7.))
                .cursor_pointer()
                .when(chosen, |d| d.bg(p.accent).text_color(gpui::white()))
                .when(!chosen, |d| d.hover(|s| s.bg(p.hover)))
                .child(
                    div()
                        .size(px(20.))
                        .flex_none()
                        .rounded(px(5.))
                        .bg(section.color())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            svg()
                                .path(paw_ui::status_icon(section.icon()))
                                .size(px(13.))
                                .text_color(gpui::white()),
                        ),
                )
                .child(div().text_size(px(13.)).child(section.title()))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.section = section;
                    view.record(None, cx);
                    cx.notify();
                }))
        });
        div()
            .w(px(SIDEBAR))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .p(px(10.))
            .gap(px(2.))
            .bg(p.sidebar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(6.))
                    .pt(px(6.))
                    .pb(px(14.))
                    .child(img(paw_ui::paw(0, 28., window)).size(px(28.)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("PawShell"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.dim)
                                    .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                            ),
                    ),
            )
            .children(items)
            .child(div().flex_1())
            .child(
                div()
                    .id("edit-file")
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .text_color(p.dim)
                    .cursor_pointer()
                    .hover(|s| s.text_color(p.text))
                    .child("Edit config.toml…")
                    .on_click(|_, _, _| crate::desktop::open_config_file()),
            )
            .into_any_element()
    }

    fn page(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = self.config.clone();
        match self.section {
            Section::MenuBar => {
                let now = jiff::Zoned::now();
                let clock = |format: &str| now.strftime(format).to_string();
                let formats = [
                    "%a %-d %b  %H:%M",
                    "%a %H:%M",
                    "%H:%M",
                    "%a %-d %b  %-I:%M %p",
                ];
                vec![
                    group(
                        p,
                        vec![
                            row(
                                p,
                                "Show the app's menus",
                                Some("The menus of the window in front, in the menu bar".into()),
                                self.switch(
                                    p,
                                    "global-menu",
                                    c.menubar.global_menu,
                                    |c, v| c.menubar.global_menu = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Notification banners",
                                Some("Takes effect after restarting PawShell.".into()),
                                self.switch(
                                    p,
                                    "notifications",
                                    c.menubar.notifications,
                                    |c, v| c.menubar.notifications = v,
                                    true,
                                    cx,
                                ),
                            ),
                        ],
                    ),
                    group(
                        p,
                        vec![row(
                            p,
                            "Clock",
                            None,
                            self.segmented(
                                p,
                                "clock",
                                formats.iter().map(|f| (clock(f), f.to_string())).collect(),
                                c.menubar.clock_format.clone(),
                                |c, v| c.menubar.clock_format = v,
                                false,
                                cx,
                            ),
                        )],
                    ),
                    footnote(
                        p,
                        "Drag the icons of the menu bar to arrange them; \
                         drag one onto Control Center to keep it there.",
                    ),
                ]
            }
            Section::Tray => self.tray_page(p, cx),
            Section::Dock => {
                let mut page = vec![
                    group(
                        p,
                        vec![
                            row(
                                p,
                                "Size",
                                None,
                                self.segmented(
                                    p,
                                    "icon-size",
                                    vec![("Small", 36.), ("Medium", 48.), ("Large", 64.)],
                                    c.dock.icon_size,
                                    |c, v| c.dock.icon_size = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Magnification",
                                None,
                                self.segmented(
                                    p,
                                    "magnification",
                                    vec![("Off", 1.), ("Small", 1.4), ("Large", 1.8)],
                                    c.dock.magnification,
                                    |c, v| c.dock.magnification = v,
                                    false,
                                    cx,
                                ),
                            ),
                        ],
                    ),
                    group(
                        p,
                        vec![
                            row(
                                p,
                                "Show running apps",
                                Some("Apps that are not kept in the dock, while they run".into()),
                                self.switch(
                                    p,
                                    "show-running",
                                    c.dock.show_running,
                                    |c, v| c.dock.show_running = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Show Trash",
                                None,
                                self.switch(
                                    p,
                                    "trash",
                                    c.dock.trash,
                                    |c, v| c.dock.trash = v,
                                    false,
                                    cx,
                                ),
                            ),
                        ],
                    ),
                    footnote(
                        p,
                        "Drag an app into the dock to keep it there, out of it to remove it.",
                    ),
                    group(
                        p,
                        vec![
                            row(
                                p,
                                "Frequently used apps first",
                                Some("In the Apps window, as the system counts them".into()),
                                self.switch(
                                    p,
                                    "apps-frequent",
                                    c.apps.frequent,
                                    |c, v| c.apps.frequent = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Find files in the Apps window",
                                Some("By their names, with the system's own search".into()),
                                self.switch(
                                    p,
                                    "apps-files",
                                    c.apps.files,
                                    |c, v| c.apps.files = v,
                                    false,
                                    cx,
                                ),
                            ),
                        ],
                    ),
                ];
                if cfg!(windows) {
                    page.insert(
                        1,
                        group(
                            p,
                            vec![row(
                                p,
                                "Blur what is under the dock",
                                None,
                                self.switch(
                                    p,
                                    "dock-blur",
                                    c.dock.blur,
                                    |c, v| c.dock.blur = v,
                                    false,
                                    cx,
                                ),
                            )],
                        ),
                    );
                }
                page
            }
            Section::Desktop => {
                let mut rows = Vec::new();
                match &c.desktop.wallpaper {
                    Some(path) => {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string());
                        rows.push(row(
                            p,
                            "Wallpaper",
                            Some(name.into()),
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(button(p, "system-wallpaper", "Use the System's").on_click(
                                    cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.change(|c| c.desktop.wallpaper = None, false, cx);
                                    }),
                                ))
                                .child(button(p, "choose-wallpaper", "Choose…").on_click(
                                    cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.choose_wallpaper(cx)
                                    }),
                                ))
                                .into_any_element(),
                        ));
                        rows.push(row(
                            p,
                            "Fit",
                            None,
                            self.segmented(
                                p,
                                "fit",
                                vec![
                                    ("Fill", WallpaperFit::Fill),
                                    ("Fit", WallpaperFit::Fit),
                                    ("Stretch", WallpaperFit::Stretch),
                                    ("Center", WallpaperFit::Center),
                                    ("Tile", WallpaperFit::Tile),
                                ],
                                c.desktop.wallpaper_fit,
                                |c, v| c.desktop.wallpaper_fit = v,
                                false,
                                cx,
                            ),
                        ));
                    }
                    None => rows.push(row(
                        p,
                        "Wallpaper",
                        Some("The system's, as its settings set it".into()),
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(button(p, "system-settings", "System Settings…").on_click(
                                |_, _, _| {
                                    platform::open_settings_page(platform::SettingsPage::Wallpaper)
                                },
                            ))
                            .child(button(p, "choose-wallpaper", "Choose…").on_click(
                                cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.choose_wallpaper(cx)
                                }),
                            ))
                            .into_any_element(),
                    )),
                }
                // Only for dynamic wallpapers, the system's too.
                let modes = self.state.read(cx).wallpaper_modes();
                let mut lost = false;
                if let Some((modes, current, no_location)) = modes
                    && modes.len() > 1
                {
                    lost = no_location;
                    let name = |mode| match mode {
                        WallpaperMode::Automatic => "Automatic",
                        WallpaperMode::Dynamic => "Dynamic",
                        WallpaperMode::Light => "Light",
                        WallpaperMode::Dark => "Dark",
                    };
                    rows.push(row(
                        p,
                        "Appearance",
                        None,
                        self.segmented(
                            p,
                            "wallpaper-mode",
                            modes.into_iter().map(|m| (name(m), m)).collect(),
                            current,
                            |c, v| c.desktop.wallpaper_mode = Some(v),
                            false,
                            cx,
                        ),
                    ));
                }
                let mut page = vec![group(p, rows)];
                if lost {
                    page.push(footnote(
                        p,
                        "Dynamic follows the sun where you are: set desktop.location in \
                         config.toml. Until then it is light or dark, as the system is.",
                    ));
                }
                page.push(group(
                    p,
                    vec![row(
                        p,
                        "Shake the mouse to find the pointer",
                        Some("Move it quickly back and forth, and the pointer grows".into()),
                        self.switch(
                            p,
                            "shake-to-find",
                            c.pointer.shake_to_find,
                            |c, v| c.pointer.shake_to_find = v,
                            false,
                            cx,
                        ),
                    )],
                ));
                page.extend(self.widgets_groups(p, cx));
                if !cfg!(windows) {
                    page.push(group(
                        p,
                        vec![
                            row(
                                p,
                                "Follow the settings of",
                                Some(
                                    "Its background, font and tools. Takes effect after restarting PawShell."
                                        .into(),
                                ),
                                self.segmented(
                                    p,
                                    "home",
                                    vec![
                                        ("Automatic", HomeDesktop::Auto),
                                        ("KDE", HomeDesktop::Kde),
                                        ("GNOME", HomeDesktop::Gnome),
                                        ("None", HomeDesktop::None),
                                    ],
                                    c.desktop.home,
                                    |c, v| c.desktop.home = v,
                                    true,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Tell X apps the look",
                                Some(
                                    "Theme, icons and font, through XSETTINGS, when no other \
                                 desktop's service does. Takes effect after restarting PawShell."
                                        .into(),
                                ),
                                self.segmented(
                                    p,
                                    "xsettings",
                                    vec![
                                        ("Automatic", Toggle::Auto),
                                        ("Always", Toggle::On),
                                        ("Never", Toggle::Off),
                                    ],
                                    c.x11.xsettings,
                                    |c, v| c.x11.xsettings = v,
                                    true,
                                    cx,
                                ),
                            ),
                        ],
                    ));
                }
                page
            }
            Section::Keyboard => self.keyboard(p, cx),
            Section::Session => {
                let secs = c.session.timeout_secs;
                vec![
                    group(
                        p,
                        vec![
                            row(
                                p,
                                "Start",
                                Some("The session started after signing in".into()),
                                self.segmented(
                                    p,
                                    "session",
                                    vec![
                                        ("PawShell", SessionKind::PawShell),
                                        ("Explorer", SessionKind::Native),
                                    ],
                                    c.session.default,
                                    |c, v| c.session.default = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Remember the last choice",
                                None,
                                self.switch(
                                    p,
                                    "remember",
                                    c.session.remember_last,
                                    |c, v| c.session.remember_last = v,
                                    false,
                                    cx,
                                ),
                            ),
                            row(
                                p,
                                "Time to choose",
                                Some(if secs == 0 {
                                    "Starts at once; hold Shift while signing in to choose".into()
                                } else {
                                    "Before the session starts by itself".into()
                                }),
                                self.stepper(
                                    p,
                                    "timeout",
                                    if secs == 0 {
                                        "None".into()
                                    } else {
                                        format!("{secs} s")
                                    },
                                    (secs > 0).then_some(
                                        (|c: &mut Config| c.session.timeout_secs -= 1)
                                            as fn(&mut Config),
                                    ),
                                    (secs < 30).then_some(
                                        (|c: &mut Config| c.session.timeout_secs += 1)
                                            as fn(&mut Config),
                                    ),
                                    cx,
                                ),
                            ),
                        ],
                    ),
                    footnote(p, "Takes effect the next time you sign in."),
                ]
            }
            Section::Windows => vec![group(
                p,
                vec![
                    row(
                        p,
                        "Hide native menu bars (Experimental)",
                        Some("Keep standard menu bars hidden after PawShell first shows their menus. \
                              Requires “Show the app's menus” in Menu Bar. \
                              After a crash, you may need to restart the affected app.".into()),
                        self.switch(
                            p,
                            "hide-native-menu-bars",
                            c.windows.hide_native_menu_bars,
                            |c, v| c.windows.hide_native_menu_bars = v,
                            false,
                            cx,
                        ),
                    ),
                    row(
                        p,
                        "Mica",
                        Some(
                            "Lets the wallpaper's colours show through window backgrounds. \
                                 Only works when PawShell runs instead of Explorer."
                                .into(),
                        ),
                        self.switch(
                            p,
                            "mica",
                            c.windows.mica,
                            |c, v| c.windows.mica = v,
                            false,
                            cx,
                        ),
                    ),
                    row(
                        p,
                        "Host the immersive shell",
                        Some(
                            "Needed to open Microsoft Store apps when Explorer is not running. \
                                 Takes effect after restarting PawShell."
                                .into(),
                        ),
                        self.switch(
                            p,
                            "immersive",
                            c.windows.immersive_shell,
                            |c, v| c.windows.immersive_shell = v,
                            true,
                            cx,
                        ),
                    ),
                ],
            )],
            Section::X11 => {
                let toggles = || {
                    vec![
                        ("Auto", Toggle::Auto),
                        ("On", Toggle::On),
                        ("Off", Toggle::Off),
                    ]
                };
                // Connecting is Windows' choice (an X server next to it);
                // elsewhere the shell runs on X11 anyway.
                let mut rows = Vec::new();
                if cfg!(windows) {
                    rows.push(row(
                        p,
                        "Connect to an X display",
                        Some("Auto: when DISPLAY is set".into()),
                        self.segmented(
                            p,
                            "x11",
                            toggles(),
                            c.x11.enabled,
                            |c, v| c.x11.enabled = v,
                            true,
                            cx,
                        ),
                    ));
                }
                rows.push(row(
                    p,
                    "PawShell's own X server",
                    Some(
                        "Auto: when there is no X display. On: also in \
                         front of one, for the apps started here. Widgets: \
                         for widgets only. Experimental"
                            .into(),
                    ),
                    self.segmented(
                        p,
                        "x-server",
                        vec![
                            ("Auto", XServer::Auto),
                            ("On", XServer::On),
                            ("Widgets", XServer::Widgets),
                            ("Off", XServer::Off),
                        ],
                        c.x11.server,
                        |c, v| c.x11.server = v,
                        true,
                        cx,
                    ),
                ));
                vec![
                    group(p, rows),
                    footnote(
                        p,
                        if cfg!(windows) {
                            "These take effect after restarting PawShell."
                        } else {
                            "Takes effect after restarting PawShell."
                        },
                    ),
                ]
            }
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(crate::theme::appearance(window));
        let scroll = self.scrollbar.read(cx).handle().clone();
        if self.drawn != self.section {
            self.drawn = self.section;
            scroll.set_offset(point(px(0.), px(0.)));
        }
        let sidebar = self.sidebar(&p, window, cx);
        let page = self.page(&p, cx);
        let notice = if let Some(err) = &self.broken {
            Some(
                div()
                    .m(px(16.))
                    .mt(px(0.))
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(hsla(0., 0.8, 0.5, 0.15))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("config.toml has a mistake: nothing is saved until it is fixed"),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(p.dim)
                            .child(err.clone()),
                    )
                    .into_any_element(),
            )
        } else if self.restart {
            Some(
                div()
                    .m(px(16.))
                    .mt(px(0.))
                    .px(px(12.))
                    .h(px(44.))
                    .rounded(px(10.))
                    .bg(p.group)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .child("Some changes take effect when PawShell restarts."),
                    )
                    .child(
                        div()
                            .id("restart")
                            .px(px(12.))
                            .h(px(26.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .bg(p.accent)
                            .text_color(gpui::white())
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .child("Restart PawShell")
                            .on_click(|_, _, cx| crate::desktop::restart_shell(cx)),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };
        let content = div()
            .flex_1()
            .h_full()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .px(px(24.))
                    .pt(px(20.))
                    .pb(px(14.))
                    .text_size(px(20.))
                    .font_weight(FontWeight::BOLD)
                    .child(self.section.title()),
            )
            .child(
                div()
                    .id("page")
                    .track_scroll(&scroll)
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(PAD))
                    .pb(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .children(page),
            )
            .children(notice);
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family(ui_font())
            .text_color(p.text)
            .bg(p.background)
            .child(
                div()
                    .absolute()
                    .size_full()
                    .flex()
                    .child(sidebar)
                    .child(div().w(px(1.)).h_full().bg(p.separator))
                    .child(content),
            )
            .child(self.scrollbar.clone())
    }
}
