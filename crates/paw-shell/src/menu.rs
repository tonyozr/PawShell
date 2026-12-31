//! Menus drawn with GPUI: the global menu, the shell menu, dock menus.
//!
//! Each level of a menu is its own small pop-up window (so it can leave the
//! window that opened it), and all levels of one menu form a session that is
//! closed together: when an item is chosen, on Escape, or when focus leaves
//! every level (a click elsewhere).

mod aim;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, BoxShadow, Context, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent,
    ParentElement, Pixels, Point, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, div, font, hsla, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder, px, relative, size,
};
use paw_core::{MenuItem, MenuItemKind, MenuSearchEntry};

use crate::motion::{Feel, Springs};
use crate::platform::{self, ShellRole};
use crate::theme::ui_font;

const HOVER_GRACE: Duration = Duration::from_millis(250);
const ROW: f32 = 24.;
const SEPARATOR: f32 = 11.;
const PAD: f32 = 5.;
const ROW_PAD_X: f32 = 8.;
const FONT_SIZE: f32 = 13.5;
const CHECK: f32 = 18.;
const SHORTCUT_GAP: f32 = 28.;
const ARROW: f32 = 18.;
const MIN_WIDTH: f32 = 160.;
/// Height of the search field row of searchable menus.
const SEARCH_ROW: f32 = 36.;
const SEARCH_MIN_WIDTH: f32 = 300.;
/// Results shown at most.
const MAX_RESULTS: usize = 40;
/// A file's icon in its row.
const FILE_ICON: f32 = 16.;
/// How far a file's row is pulled before it is dragged.
const DRAG_START: f32 = 5.;
/// Fills a sensitive row. Fast at first, so the press answers at once;
/// the end crawls, so letting go still cancels. Full at about 0.7s.
const CHARGE: Feel = Feel::new(0.62, 1.);
/// Lets go: the fill falls back, keeping whatever speed it had.
const RETREAT: Feel = Feel::new(0.36, 0.86);
/// A tap that never really started still moves, so the row is seen to answer.
const FLINCH: f32 = 0.22;
/// The fill has arrived. The command follows a moment later, while it rests full.
const COMMIT_AT: f32 = 0.992;
const COMMIT_BEAT: Duration = Duration::from_millis(90);

thread_local! {
    /// Files' icons for menu rows (`None`: loading, or none to be had).
    static FILE_ICONS: RefCell<std::collections::HashMap<std::path::PathBuf, Option<Arc<gpui::RenderImage>>>> =
        RefCell::new(std::collections::HashMap::new());
}

/// They are read again: the theme changed, and some with it.
pub fn forget_file_icons() {
    FILE_ICONS.with(|icons| icons.borrow_mut().clear());
}

/// A file row's icon; starts loading it (and redraws the menu) if needed.
fn file_icon(
    icon: &Option<paw_core::MenuIcon>,
    cx: &mut Context<MenuView>,
) -> Option<Arc<gpui::RenderImage>> {
    let Some(paw_core::MenuIcon::File(path)) = icon else {
        return None;
    };
    let known = FILE_ICONS.with(|icons| icons.borrow().get(path).cloned());
    if let Some(known) = known {
        return known;
    }
    FILE_ICONS.with(|icons| {
        let mut icons = icons.borrow_mut();
        if icons.len() > 400 {
            icons.clear();
        }
        icons.insert(path.clone(), None);
    });
    let path = path.clone();
    cx.spawn(async move |this, cx| {
        let icon = cx
            .background_executor()
            .spawn({
                let path = path.clone();
                async move { platform::file_icon(&path, 32) }
            })
            .await
            .and_then(paw_ui::render_image);
        FILE_ICONS.with(|icons| icons.borrow_mut().insert(path, icon));
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
    None
}

/// Where a menu appears, in screen coordinates (logical pixels).
#[derive(Clone, Copy, Debug)]
pub enum Placement {
    /// Top-left corner at the point (menu bar menus).
    Below(Point<Pixels>),
    /// Bottom-left corner at the point (dock menus).
    Above(Point<Pixels>),
    /// Next to a parent menu row: right of `right`, or left of `left` if
    /// there is no room; top aligned with `top`.
    Beside {
        left: Pixels,
        right: Pixels,
        top: Pixels,
    },
}

/// Receives the command id of the chosen item.
pub type OnSelect = Box<dyn FnOnce(u64, &mut App)>;
type OnClose = Box<dyn FnOnce(&mut App)>;

/// Menu search ("Help → Search" on macOS): a search field on top of the
/// menu that finds commands anywhere in the app's menus.
pub struct MenuSearch {
    /// Reads every command; called once, when the user starts typing.
    pub load: SearchLoader,
    /// Runs the chosen command.
    pub invoke: SearchInvoke,
}

pub type SearchLoader = Box<dyn Fn() -> Vec<MenuSearchEntry>>;
pub type SearchInvoke = Box<dyn Fn(u64, &mut App)>;

struct SearchState {
    spec: MenuSearch,
    entries: RefCell<Option<Rc<Vec<MenuSearchEntry>>>>,
}

impl SearchState {
    fn entries(&self) -> Rc<Vec<MenuSearchEntry>> {
        self.entries
            .borrow_mut()
            .get_or_insert_with(|| Rc::new((self.spec.load)()))
            .clone()
    }
}

struct Session {
    hover: aim::Hover<Task<()>>,
    /// Window of each open level; index = level.
    levels: Vec<AnyWindowHandle>,
    search: Option<Rc<SearchState>>,
    on_select: Option<OnSelect>,
    on_close: Option<OnClose>,
    closed: bool,
    /// Levels asked for whose windows are not built yet: one of them is
    /// about to take the keyboard.
    building: usize,
}

/// A handle to an open menu.
#[derive(Clone)]
pub struct MenuHandle(Rc<RefCell<Session>>);

impl MenuHandle {
    pub fn is_open(&self) -> bool {
        !self.0.borrow().closed
    }

    /// Closes every level of the menu. Safe from any context: the windows
    /// and the callbacks are dealt with once the current update is over, so
    /// a view may close its menu from its own handlers (the callbacks often
    /// update that same view, which GPUI forbids while it is updating).
    pub fn close(&self, cx: &mut App) {
        OPEN.with(|open| open.borrow_mut().retain(|m| !Rc::ptr_eq(&m.0, &self.0)));
        if OPEN.with(|open| open.borrow().is_empty()) {
            // Unhooks, and ends the task listening to it.
            WATCH.with(|w| w.borrow_mut().take());
        }
        let (levels, on_close) = {
            let mut session = self.0.borrow_mut();
            if session.closed {
                return;
            }
            session.closed = true;
            session.hover.reset();
            session.on_select = None;
            (std::mem::take(&mut session.levels), session.on_close.take())
        };
        cx.defer(move |cx| {
            for window in levels {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
            if let Some(on_close) = on_close {
                on_close(cx);
            }
        });
    }

    /// Runs a command found by search.
    fn select_found(&self, command: u64, cx: &mut App) {
        let search = self.0.borrow().search.clone();
        self.close(cx);
        if let Some(search) = search {
            cx.defer(move |cx| (search.spec.invoke)(command, cx));
        }
    }

    fn select(&self, command: u64, cx: &mut App) {
        let on_select = self.0.borrow_mut().on_select.take();
        self.close(cx);
        if let Some(on_select) = on_select {
            cx.defer(move |cx| on_select(command, cx));
        }
    }

    /// Closes the levels deeper than `level`.
    fn truncate(&self, level: usize, cx: &mut App) {
        let deeper: Vec<_> = {
            let mut session = self.0.borrow_mut();
            if session.levels.len() <= level + 1 {
                return;
            }
            session.levels.drain(level + 1..).collect()
        };
        cx.defer(move |cx| {
            for window in deeper {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    fn level_window(&self, level: usize) -> Option<AnyWindowHandle> {
        self.0.borrow().levels.get(level).copied()
    }

    /// Focus left one of our windows: close the menu unless another of its
    /// levels took it (checked a moment later, once activation settled).
    fn check_focus(&self, cx: &mut App) {
        let handle = self.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            cx.update(|cx| {
                if handle.0.borrow().building > 0 {
                    // A new level is on its way (the pointer went to
                    // another submenu): it takes the keyboard when built.
                    return;
                }
                let levels = handle.0.borrow().levels.clone();
                let any_active = levels.iter().any(|w| {
                    w.update(cx, |_, window, _| window.is_window_active())
                        .unwrap_or(false)
                });
                if !any_active {
                    handle.close(cx);
                }
            });
        })
        .detach();
    }
}

thread_local! {
    /// Menus currently open (normally at most one).
    static OPEN: RefCell<Vec<MenuHandle>> = const { RefCell::new(Vec::new()) };
    /// Watches for clicks outside while any menu is open.
    static WATCH: RefCell<Option<platform::ClickWatch>> = const { RefCell::new(None) };
}

/// Is any menu open (e.g. one that replaced the menu being closed)?
pub fn any_open() -> bool {
    OPEN.with(|open| !open.borrow().is_empty())
}

/// Closes every open menu, e.g. when the user clicks the wallpaper or dock.
pub fn close_all(cx: &mut App) {
    let open = OPEN.with(|open| open.borrow().clone());
    for menu in open {
        menu.close(cx);
    }
}

fn ensure_click_watch(cx: &mut App) {
    if WATCH.with(|w| w.borrow().is_some()) {
        return;
    }
    let (tx, rx) = async_channel::bounded::<()>(4);
    let Some(watch) = platform::watch_foreign_clicks(move || {
        let _ = tx.try_send(());
    }) else {
        return;
    };
    WATCH.with(|w| *w.borrow_mut() = Some(watch));
    cx.spawn(async move |cx| {
        while rx.recv().await.is_ok() {
            cx.update(close_all);
        }
    })
    .detach();
}

/// Opens a menu. `on_select` receives the command id of the chosen item;
/// `on_close` runs whenever the menu goes away (chosen or dismissed).
pub fn open(
    items: Vec<MenuItem>,
    placement: Placement,
    on_select: impl FnOnce(u64, &mut App) + 'static,
    on_close: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) -> MenuHandle {
    open_searchable(items, placement, None, on_select, on_close, cx)
}

/// Like [`open`], with a search field on top when `search` is given.
pub fn open_searchable(
    items: Vec<MenuItem>,
    placement: Placement,
    search: Option<MenuSearch>,
    on_select: impl FnOnce(u64, &mut App) + 'static,
    on_close: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) -> MenuHandle {
    let handle = MenuHandle(Rc::new(RefCell::new(Session {
        levels: Vec::new(),
        hover: aim::Hover::new(),
        search: search.map(|spec| {
            Rc::new(SearchState {
                spec,
                entries: RefCell::new(None),
            })
        }),
        on_select: Some(Box::new(on_select)),
        on_close: Some(Box::new(on_close)),
        closed: false,
        building: 0,
    })));
    OPEN.with(|open| open.borrow_mut().push(handle.clone()));
    ensure_click_watch(cx);
    open_level(&handle, items, placement, 0, None, cx);
    handle
}

fn open_level(
    session: &MenuHandle,
    items: Vec<MenuItem>,
    placement: Placement,
    level: usize,
    selected: Option<usize>,
    cx: &mut App,
) {
    // A submenu is opened a moment after it was asked for: the menu may
    // have closed meanwhile (the window's build checks again).
    if session.0.borrow().closed {
        return;
    }
    let searchable = level == 0 && session.0.borrow().search.is_some();
    let mut menu_size = measure(&items, cx);
    if searchable {
        menu_size.height += px(SEARCH_ROW);
        if items.is_empty() {
            menu_size.height -= px(PAD);
        }
        menu_size.width = menu_size.width.max(px(SEARCH_MIN_WIDTH));
    }
    let anchor = match placement {
        Placement::Below(p) | Placement::Above(p) => p,
        Placement::Beside { left, right, top } => point((left + right) / 2., top),
    };
    let on = crate::screens::at(anchor, cx);
    let screen = on.map(|s| s.bounds());
    if let Some(s) = screen {
        menu_size.height = menu_size.height.min(s.size.height - px(8.));
    }
    let mut origin = match placement {
        Placement::Below(p) => p,
        Placement::Above(p) => point(p.x, p.y - menu_size.height),
        Placement::Beside { left, right, top } => {
            let fits_right =
                screen.is_none_or(|s| right + menu_size.width <= s.origin.x + s.size.width);
            let x = if fits_right {
                right
            } else {
                left - menu_size.width
            };
            point(x, top - px(PAD))
        }
    };
    if let Some(s) = screen {
        let max_x = s.origin.x + s.size.width - menu_size.width - px(4.);
        let max_y = s.origin.y + s.size.height - menu_size.height - px(4.);
        origin.x = origin.x.min(max_x).max(s.origin.x + px(4.));
        origin.y = origin.y.min(max_y).max(s.origin.y);
    }

    let session = session.clone();
    session.0.borrow_mut().building += 1;
    let pending = session.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: menu_size,
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: on.map_or(WindowKind::PopUp, |s| s.panel(ShellRole::Menu, origin)),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // Without it GPUI takes the primary one, and a place that is not
            // on that for a mistake.
            display_id: on.map(|s| s.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            let this = window.window_handle();
            // GPUI builds the window later than it was asked for: by then
            // the menu may be closed (the pointer went on to another title)
            // or this level's parent gone; the window then goes at once,
            // as nothing else knows of it.
            let replaced = {
                let mut s = session.0.borrow_mut();
                s.building -= 1;
                if s.closed || s.levels.len() < level {
                    vec![this]
                } else {
                    let replaced = s.levels.split_off(level);
                    s.levels.push(this);
                    replaced
                }
            };
            if !replaced.is_empty() {
                cx.defer(move |cx| {
                    for window in replaced {
                        let _ = window.update(cx, |_, window, _| window.remove_window());
                    }
                });
            }
            cx.new(|cx| MenuView::new(session, items, level, selected, window, cx))
        },
    );
    cx.spawn(async move |_| {
        if let Err(err) = opened.await {
            pending.0.borrow_mut().building -= 1;
            log::error!("menu window: {err:#}");
        }
    })
    .detach();
}

/// Width of a line of menu text: per-glyph advances, which is all the
/// app-level text system offers; slightly generous since kerning is ignored.
fn text_width(text: &str, cx: &App) -> Pixels {
    let system = cx.text_system();
    let font_id = system.resolve_font(&font(ui_font()));
    let size = px(FONT_SIZE);
    let fallback = system.em_width(font_id, size).unwrap_or(size) * 0.6;
    text.chars()
        .map(|ch| {
            system
                .advance(font_id, size, ch)
                .map(|a| a.width)
                .unwrap_or(fallback)
        })
        .fold(px(0.), |a, b| a + b)
        * 1.04
}

fn measure(items: &[MenuItem], cx: &App) -> gpui::Size<Pixels> {
    let mut width = px(MIN_WIDTH);
    let mut height = px(PAD * 2.);
    for item in items {
        if let MenuItemKind::Separator = item.kind {
            height += px(SEPARATOR);
            continue;
        }
        height += px(ROW);
        let mut w = px(CHECK + ROW_PAD_X * 2. + PAD * 2. + 8.) + text_width(&item.label, cx);
        if let Some(shortcut) = &item.shortcut {
            w += px(SHORTCUT_GAP) + text_width(shortcut, cx);
        }
        if let MenuItemKind::Submenu(_) = item.kind {
            w += px(ARROW);
        }
        width = width.max(w);
    }
    size(width.ceil(), height)
}

pub(crate) struct MenuColors {
    pub background: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub dim: Hsla,
    pub separator: Hsla,
    pub accent: Hsla,
}

pub(crate) fn colors(appearance: WindowAppearance) -> MenuColors {
    let accent = crate::theme::accent();
    let glass = crate::theme::glass;
    match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => MenuColors {
            background: glass(hsla(240. / 360., 0.05, 0.16, 0.72)),
            border: hsla(0., 0., 1., 0.14),
            text: hsla(0., 0., 1., 0.92),
            dim: hsla(0., 0., 1., 0.38),
            separator: hsla(0., 0., 1., 0.12),
            accent,
        },
        _ => MenuColors {
            background: glass(hsla(0., 0., 0.985, 0.70)),
            border: hsla(0., 0., 1., 0.65),
            text: hsla(0., 0., 0.08, 0.95),
            dim: hsla(0., 0., 0.08, 0.38),
            separator: hsla(0., 0., 0., 0.10),
            accent,
        },
    }
}

struct MenuView {
    /// A row pressed (where): pulled far enough, a file row is dragged.
    press: Option<(usize, gpui::Point<Pixels>)>,
    session: MenuHandle,
    items: Vec<MenuItem>,
    /// Search field (top level of a searchable menu only).
    search: Option<Rc<SearchState>>,
    query: String,
    /// The menu's own items, shown while the query is empty.
    own_items: Vec<MenuItem>,
    /// `items` are search results (their ids are the app's commands).
    showing_results: bool,
    level: usize,
    selected: Option<usize>,
    /// Row whose submenu is open.
    child: Option<usize>,
    focus: FocusHandle,
    /// Alt is held: rows with an alternate show it.
    alt: bool,
    _activation: Subscription,
    /// Watches Alt: the menu does not always have the keyboard (on
    /// Windows the app it belongs to may keep it), so the key's changes
    /// would not reach it.
    _alt_watch: Option<Task<()>>,
    /// Fill of rows that must be held (0–1), one spring each.
    hold_fill: Springs<usize>,
    /// The row whose button or key is down.
    holding: Option<usize>,
    /// A hold that finished. The command runs once the fill has been seen full.
    committed: Option<usize>,
}

impl MenuView {
    fn new(
        session: MenuHandle,
        mut items: Vec<MenuItem>,
        level: usize,
        selected: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // As the app gave them, whatever Alt does.
        let own_items = items.clone();
        // Opened with Alt held: the alternates show from the start.
        let alt = crate::platform::alt_held();
        if alt {
            for item in &mut items {
                item.swap_alternate();
            }
        }
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                let session = this.session.clone();
                cx.defer(move |cx| session.check_focus(cx));
            }
        });
        let search = if level == 0 {
            session.0.borrow().search.clone()
        } else {
            None
        };
        let alt_watch = cfg!(windows).then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(40))
                        .await;
                    let held = crate::platform::alt_held();
                    if this.update(cx, |view, cx| view.set_alt(held, cx)).is_err() {
                        break;
                    }
                }
            })
        });
        MenuView {
            press: None,
            session,
            own_items,
            items,
            search,
            query: String::new(),
            showing_results: false,
            level,
            selected,
            child: None,
            focus,
            alt,
            _activation: activation,
            _alt_watch: alt_watch,
            hold_fill: Springs::new(0.),
            holding: None,
            committed: None,
        }
    }

    /// Alt pressed or let go: rows with an alternate show the other one.
    fn set_alt(&mut self, alt: bool, cx: &mut Context<Self>) {
        if alt != self.alt {
            self.alt = alt;
            // The row under the pointer may now be a different command.
            self.cancel_hold(cx);
            for item in &mut self.items {
                item.swap_alternate();
            }
            cx.notify();
        }
    }

    /// Starts filling `index`. A repeat of the same press does not start over,
    /// so a key that repeats keeps the charge it already has.
    fn begin_hold(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.committed.is_some() || self.holding == Some(index) {
            return;
        }
        if !self
            .items
            .get(index)
            .is_some_and(|item| item.hold && item.enabled)
        {
            return;
        }
        if let Some(prev) = self.holding.take() {
            self.hold_fill.go(prev, 0., RETREAT);
        }
        self.holding = Some(index);
        self.hold_fill.go(index, 1., CHARGE);
        cx.notify();
    }

    /// The press let go before the fill arrived.
    fn release_hold(&mut self, flinch: bool, cx: &mut Context<Self>) {
        let Some(index) = self.holding.take() else {
            return;
        };
        if flinch && self.hold_fill.get(&index) < 0.06 {
            self.hold_fill.set(index, FLINCH);
        }
        self.hold_fill.go(index, 0., RETREAT);
        cx.notify();
    }

    /// Drops a hold outright: the row changed identity, or the menu did.
    fn cancel_hold(&mut self, cx: &mut Context<Self>) {
        let pending = self.committed.take().is_some();
        self.release_hold(false, cx);
        if pending {
            cx.notify();
        }
    }

    /// Moves the fills, and when one has arrived waits a beat so the full
    /// row can be seen before the command runs.
    fn advance_hold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moving = self.hold_fill.step(Instant::now());
        if self.committed.is_none()
            && let Some(index) = self.holding
            && self.hold_fill.get(&index) >= COMMIT_AT
        {
            self.holding = None;
            self.hold_fill.set(index, 1.);
            self.committed = Some(index);
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(COMMIT_BEAT).await;
                let _ = this.update_in(cx, |view, window, cx| {
                    if view.committed == Some(index) {
                        view.committed = None;
                        view.activate(index, window, cx);
                    }
                });
            })
            .detach();
        }
        if moving || self.holding.is_some() || self.committed.is_some() {
            window.request_animation_frame();
        }
    }

    fn header_height(&self) -> Pixels {
        px(if self.search.is_some() {
            SEARCH_ROW
        } else {
            0.
        })
    }

    fn row_top(&self, index: usize) -> Pixels {
        let mut y = px(PAD) + self.header_height();
        for item in &self.items[..index] {
            y += px(if matches!(item.kind, MenuItemKind::Separator) {
                SEPARATOR
            } else {
                ROW
            });
        }
        y
    }

    fn pointer_move(
        &mut self,
        index: usize,
        event: &gpui::MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        {
            let mut session = self.session.0.borrow_mut();
            session.hover.enter(self.level);
            session.hover.pending = None;
        }
        let at = window.bounds().origin + event.position;
        let position = (f32::from(at.x), f32::from(at.y));
        if event.pressed_button.is_none()
            && self.holding.is_none()
            && self.child.is_some_and(|owner| owner != index)
            && let Some(child) = self.session.level_window(self.level + 1)
            && let Ok(bounds) = child.update(cx, |_, window, _| window.bounds())
            && self.session.0.borrow_mut().hover.aim.approaches(
                position,
                (bounds.origin.x.into(), bounds.origin.y.into()),
                (bounds.right().into(), bounds.bottom().into()),
            )
        {
            // A stop means the user wants this sibling. The parent stops
            // receiving moves when the pointer enters the child window.
            let local = event.position;
            let task = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(HOVER_GRACE).await;
                let _ = this.update_in(cx, |view, window, cx| {
                    if window.is_window_hovered()
                        && window.mouse_position() == local
                        && view.session.is_open()
                        && view.session.level_window(view.level + 1) == Some(child)
                    {
                        view.session.0.borrow_mut().hover.aim.start(position);
                        view.hover(index, window, cx);
                    }
                });
            });
            self.session.0.borrow_mut().hover.pending = Some(task);
            return;
        }
        self.session.0.borrow_mut().hover.aim.start(position);
        self.hover(index, window, cx);
    }

    fn hover(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(index) {
            return;
        }
        if self.holding.is_some_and(|held| held != index) {
            self.release_hold(false, cx);
        }
        self.selected = Some(index);
        cx.notify();
        let item = &self.items[index];
        if item.enabled && matches!(item.kind, MenuItemKind::Submenu(_)) {
            self.open_child(index, false, window, cx);
        } else if self.child.take().is_some() {
            self.close_children(cx);
            // Take the keyboard back from the closed submenu.
            window.activate_window();
        }
    }

    /// A file's row pulled away: the file is dragged out to whatever is
    /// below (the menu goes, as a stack does on the Mac).
    fn maybe_drag(&mut self, event: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        let Some((pressed, at)) = self.press else {
            return;
        };
        if event.pressed_button != Some(gpui::MouseButton::Left) {
            self.press = None;
            return;
        }
        let d = event.position - at;
        if f32::from(d.x).hypot(f32::from(d.y)) < DRAG_START {
            return;
        }
        let Some(paw_core::MenuIcon::File(path)) =
            self.items.get(pressed).and_then(|i| i.icon.clone())
        else {
            self.press = None;
            return;
        };
        self.press = None;
        close_all(cx);
        // Outside this handler: the drag runs a modal loop.
        cx.spawn(async move |_, _| platform::drag_file(&path))
            .detach();
    }

    fn close_children(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let level = self.level;
        cx.defer(move |cx| session.truncate(level, cx));
    }

    fn open_child(
        &mut self,
        index: usize,
        by_keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let MenuItemKind::Submenu(items) = &self.items[index].kind else {
            return;
        };
        if self.child == Some(index) {
            return;
        }
        self.child = Some(index);
        let items = items.clone();
        let bounds = window.bounds();
        let placement = Placement::Beside {
            left: bounds.origin.x + px(2.),
            right: bounds.origin.x + bounds.size.width - px(2.),
            top: bounds.origin.y + self.row_top(index),
        };
        let first = by_keyboard
            .then(|| items.iter().position(MenuItem::is_selectable))
            .flatten();
        let session = self.session.clone();
        let level = self.level + 1;
        cx.defer(move |cx| {
            session.truncate(level - 1, cx);
            open_level(&session, items, placement, level, first, cx);
        });
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let item = &self.items[index];
        if !item.enabled {
            return;
        }
        match item.kind {
            MenuItemKind::Command(id) if self.showing_results => {
                let session = self.session.clone();
                cx.defer(move |cx| session.select_found(id, cx));
            }
            MenuItemKind::Command(id) => {
                let session = self.session.clone();
                cx.defer(move |cx| session.select(id, cx));
            }
            MenuItemKind::Submenu(_) => self.open_child(index, true, window, cx),
            MenuItemKind::Separator => {}
        }
    }

    fn step(&mut self, forward: bool) {
        let n = self.items.len();
        if n == 0 {
            return;
        }
        let mut i = self.selected.unwrap_or(if forward { n - 1 } else { 0 });
        for _ in 0..n {
            i = if forward {
                (i + 1) % n
            } else {
                (i + n - 1) % n
            };
            if self.items[i].is_selectable() {
                self.selected = Some(i);
                return;
            }
        }
    }

    /// Re-runs the search and resizes the menu to the results.
    fn set_query(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = self.search.clone() else {
            return;
        };
        self.cancel_hold(cx);
        self.query = query;
        if self.child.take().is_some() {
            self.close_children(cx);
        }
        if self.query.trim().is_empty() {
            self.items = self.own_items.clone();
            if self.alt {
                for item in &mut self.items {
                    item.swap_alternate();
                }
            }
            self.showing_results = false;
            self.selected = None;
        } else {
            let entries = search.entries();
            self.items = search_results(&entries, &self.query);
            self.showing_results = true;
            self.selected = self.items.iter().position(MenuItem::is_selectable);
        }
        let mut wanted = measure(&self.items, cx);
        wanted.height += px(SEARCH_ROW);
        if self.items.is_empty() {
            wanted.height -= px(PAD);
        }
        let current = window.bounds().size;
        let display_height = window
            .display(cx)
            .map(|d| d.bounds().size.height - px(8.))
            .unwrap_or(px(2000.));
        window.resize(size(
            current.width.max(wanted.width),
            wanted.height.min(display_height),
        ));
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.session.0.borrow_mut().hover.reset();
        if self.search.is_some() {
            let keystroke = &event.keystroke;
            let modifiers = keystroke.modifiers;
            match keystroke.key.as_str() {
                "backspace" if !self.query.is_empty() => {
                    let mut query = self.query.clone();
                    if modifiers.control {
                        query.clear();
                    } else {
                        query.pop();
                    }
                    self.set_query(query, window, cx);
                    return;
                }
                "escape" if !self.query.is_empty() => {
                    self.set_query(String::new(), window, cx);
                    return;
                }
                "space" if self.query.is_empty() => {}
                _ => {
                    let typed = keystroke
                        .key_char
                        .as_ref()
                        .filter(|_| !modifiers.control && !modifiers.alt && !modifiers.platform)
                        .filter(|t| !t.chars().any(char::is_control));
                    if let Some(text) = typed {
                        let query = format!("{}{text}", self.query);
                        self.set_query(query, window, cx);
                        return;
                    }
                }
            }
        }
        match event.keystroke.key.as_str() {
            "down" => {
                self.release_hold(false, cx);
                self.step(true);
            }
            "up" => {
                self.release_hold(false, cx);
                self.step(false);
            }
            "enter" | "space" => {
                if let Some(i) = self.selected {
                    if self.items[i].hold && self.items[i].enabled {
                        // A repeating key keeps the charge; it does not start
                        // one on a row the pointer (or an arrow) has since left.
                        if !event.is_held || self.holding == Some(i) {
                            self.begin_hold(i, cx);
                        }
                    } else {
                        self.activate(i, window, cx);
                    }
                }
            }
            "right" => {
                self.release_hold(false, cx);
                if let Some(i) = self.selected
                    && matches!(self.items[i].kind, MenuItemKind::Submenu(_))
                {
                    self.open_child(i, true, window, cx);
                }
            }
            "left" | "escape" if self.level > 0 => {
                self.release_hold(false, cx);
                let session = self.session.clone();
                let parent = self.level - 1;
                cx.defer(move |cx| {
                    session.truncate(parent, cx);
                    if let Some(window) = session.level_window(parent) {
                        let _ = window.update(cx, |view, window, cx| {
                            window.activate_window();
                            if let Ok(view) = view.downcast::<MenuView>() {
                                view.update(cx, |view, _| view.child = None);
                            }
                        });
                    }
                });
            }
            "escape" => {
                self.release_hold(false, cx);
                let session = self.session.clone();
                cx.defer(move |cx| session.close(cx));
            }
            _ => return,
        }
        cx.notify();
    }
}

/// Commands matching `query`, best first: label starts with it, a word of
/// the label does, the label contains it, the menu path does.
fn search_results(entries: &[MenuSearchEntry], query: &str) -> Vec<MenuItem> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<(u8, &MenuSearchEntry)> = entries
        .iter()
        .filter_map(|e| {
            let label = e.label.to_lowercase();
            let rank = if label.starts_with(&query) {
                0
            } else if label
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w.starts_with(&query))
            {
                1
            } else if label.contains(&query) {
                2
            } else if e.path.iter().any(|p| p.to_lowercase().contains(&query)) {
                3
            } else {
                return None;
            };
            Some((rank, e))
        })
        .collect();
    found.sort_by_key(|(rank, e)| (*rank, !e.enabled));
    if found.is_empty() {
        return vec![MenuItem::command("No matching menu items", 0).disabled()];
    }
    found
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, e)| {
            // Where it lives, dimmed on the right: "File ▸ Export".
            let place = e.path.join(" ▸ ");
            let hint = match (&e.shortcut, place.is_empty()) {
                (Some(shortcut), true) => shortcut.clone(),
                (Some(shortcut), false) => format!("{place}   {shortcut}"),
                (None, _) => place,
            };
            let mut item = MenuItem::command(e.label.clone(), e.command);
            item.enabled = e.enabled;
            if !hint.is_empty() {
                item = item.shortcut(hint);
            }
            item
        })
        .collect()
}

/// The row lighting up from the left as a hold charges.
fn hold_wash(shown: f32, highlighted: bool, committed: bool, accent: Hsla) -> impl IntoElement {
    // While it charges, the light stays soft at its tail and bright at the
    // edge that is still moving. Once it arrives, the whole row blooms.
    let (from, to) = if highlighted {
        if committed {
            (hsla(0., 0., 1., 0.34), hsla(0., 0., 1., 0.52))
        } else {
            (hsla(0., 0., 1., 0.04), hsla(0., 0., 1., 0.46))
        }
    } else {
        (accent.alpha(0.), accent.alpha(0.45))
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .h_full()
        .w(relative(shown))
        .bg(linear_gradient(
            90.,
            linear_color_stop(from, 0.),
            linear_color_stop(to, 1.),
        ))
        .when(highlighted, |d| {
            d.shadow(vec![BoxShadow {
                color: hsla(0., 0., 1., 0.3),
                offset: point(px(0.), px(0.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
                inset: false,
            }])
        })
}

impl Render for MenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI refreshes the window on WM_MOUSELEAVE without a MouseExitEvent.
        #[cfg(windows)]
        if !window.is_window_hovered() {
            self.session.0.borrow_mut().hover.leave(self.level);
        }
        self.advance_hold(window, cx);
        let c = colors(crate::theme::appearance(window));
        // Long menus scroll inside a screen-high window.
        let mut list = div()
            .id("menu-rows")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .on_scroll(cx.listener(|view, _: &gpui::ScrollEvent, _, _| {
                // Rows can move under a stationary pointer.
                view.session.0.borrow_mut().hover.reset();
            }))
            .px(px(PAD))
            .pb(px(PAD))
            .when(self.search.is_none(), |d| d.pt(px(PAD)))
            .flex()
            .flex_col();

        for (i, item) in self.items.iter().enumerate() {
            if let MenuItemKind::Separator = item.kind {
                list = list.child(
                    div()
                        .h(px(SEPARATOR))
                        .flex_none()
                        .px(px(ROW_PAD_X))
                        .flex()
                        .items_center()
                        .child(div().h(px(1.)).w_full().bg(c.separator)),
                );
                continue;
            }
            let highlighted = item.enabled && (self.selected == Some(i) || self.child == Some(i));
            let fg = if !item.enabled {
                c.dim
            } else if highlighted {
                hsla(0., 0., 1., 1.)
            } else {
                c.text
            };
            let shortcut_fg = if highlighted {
                hsla(0., 0., 1., 0.8)
            } else {
                c.dim
            };
            let label: SharedString = item.label.clone().into();
            let shown = self.hold_fill.get(&i).clamp(0., 1.);
            let committed = self.committed == Some(i);
            let mut row = div()
                .id(("menu-row", i))
                .h(px(ROW))
                .flex_none()
                .relative()
                .overflow_hidden()
                .px(px(ROW_PAD_X))
                .flex()
                .items_center()
                .rounded(px(5.))
                .text_color(fg)
                .when(highlighted, |d| d.bg(c.accent));
            if item.hold && shown > 0.004 {
                row = row.child(hold_wash(shown, highlighted, committed, c.accent));
            }
            list = list.child(
                row.child(
                    div()
                        .w(px(CHECK))
                        .flex_none()
                        .flex()
                        .items_center()
                        .when(item.checked, |d| d.child("✓"))
                        .when(
                            !item.checked && item.icon == Some(paw_core::MenuIcon::Paw),
                            |d| d.child(gpui::img(paw_ui::round_paw(0, 15., window)).size(px(15.))),
                        )
                        .when_some(file_icon(&item.icon, cx), |d, icon| {
                            d.child(gpui::img(icon).size(px(FILE_ICON)))
                        }),
                )
                .child(div().flex_1().whitespace_nowrap().child(label))
                .when_some(item.shortcut.clone(), |d, shortcut| {
                    d.child(
                        div()
                            .pl(px(SHORTCUT_GAP))
                            .flex_none()
                            .text_color(shortcut_fg)
                            .child(shortcut),
                    )
                })
                .when(matches!(item.kind, MenuItemKind::Submenu(_)), |d| {
                    d.child(
                        div()
                            .w(px(ARROW))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .child("›"),
                    )
                })
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                        let deferred = this.session.0.borrow_mut().hover.press(this.level);
                        if deferred {
                            this.hover(i, window, cx);
                        }
                        this.press = Some((i, event.position));
                        if this
                            .items
                            .get(i)
                            .is_some_and(|item| item.hold && item.enabled)
                        {
                            this.begin_hold(i, cx);
                        } else {
                            this.release_hold(false, cx);
                        }
                    }),
                )
                .on_mouse_up(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _: &gpui::MouseUpEvent, _, cx| {
                        if this.holding == Some(i) {
                            this.release_hold(true, cx);
                        }
                    }),
                )
                .on_mouse_up_out(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _: &gpui::MouseUpEvent, _, cx| {
                        if this.holding == Some(i) {
                            this.release_hold(false, cx);
                        }
                    }),
                )
                .on_mouse_move(cx.listener(
                    move |this, event: &gpui::MouseMoveEvent, window, cx| {
                        this.pointer_move(i, event, window, cx);
                        this.maybe_drag(event, cx);
                    },
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.press = None;
                    // Letting go early never runs it; a finished hold already
                    // scheduled the command.
                    if this.items.get(i).is_some_and(|item| item.hold) {
                        this.release_hold(true, cx);
                        return;
                    }
                    this.activate(i, window, cx)
                })),
            );
        }
        let frame = div()
            .track_focus(&self.focus)
            // The triangle is one-way. Returning from a child should
            // immediately select whichever parent row the pointer enters.
            .on_mouse_move(cx.listener(|view, _: &gpui::MouseMoveEvent, _, _| {
                // Include padding and separators, even if the exit was missed.
                view.session.0.borrow_mut().hover.enter(view.level);
            }))
            .on_mouse_exit(cx.listener(|view, _: &gpui::MouseExitEvent, _, _| {
                view.session.0.borrow_mut().hover.leave(view.level);
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(|view, event: &KeyUpEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    view.release_hold(true, cx);
                }
            }))
            .on_modifiers_changed(cx.listener(|view, event: &ModifiersChangedEvent, _, cx| {
                view.set_alt(event.modifiers.alt, cx)
            }))
            .size_full()
            .flex()
            .flex_col()
            .font_family(ui_font())
            .text_size(px(FONT_SIZE))
            .text_color(c.text)
            .relative()
            .overflow_hidden()
            .rounded(px(8.))
            // Glass: blurred wallpaper, then the tint, then the rows.
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::MENU_GLASS,
            ))
            .child(div().absolute().size_full().bg(c.background));
        let frame = match &self.search {
            Some(_) => {
                let empty = self.query.is_empty();
                let text: SharedString = if empty {
                    "Search menus".into()
                } else {
                    self.query.clone().into()
                };
                let caret = || div().w(px(1.5)).h(px(15.)).bg(c.text);
                frame.child(
                    div().h(px(SEARCH_ROW)).flex_none().p(px(PAD)).child(
                        div()
                            .size_full()
                            .px(px(ROW_PAD_X))
                            .flex()
                            .items_center()
                            .gap(px(1.))
                            .rounded(px(6.))
                            .bg(c.separator)
                            .when(empty, |d| {
                                d.child(caret())
                                    .child(div().pl(px(3.)).text_color(c.dim).child(text.clone()))
                            })
                            .when(!empty, |d| d.child(text.clone()).child(caret())),
                    ),
                )
            }
            None => frame,
        };
        frame.child(list).child(
            // The rim, above everything.
            div()
                .absolute()
                .size_full()
                .rounded(px(8.))
                .border_1()
                .border_color(c.border),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(label: &str, path: &[&str], command: u64) -> MenuSearchEntry {
        MenuSearchEntry {
            label: label.into(),
            path: path.iter().map(|p| p.to_string()).collect(),
            shortcut: None,
            enabled: true,
            command,
        }
    }

    #[test]
    fn search_ranks_and_shows_place() {
        let entries = vec![
            entry("Open Recent", &["File"], 1),
            entry("Open…", &["File"], 2),
            entry("Reopen Closed Tab", &["History"], 3),
            entry("Zoom In", &["View", "Zoom"], 4),
        ];
        let found = search_results(&entries, "open");
        let ids: Vec<_> = found
            .iter()
            .map(|i| match i.kind {
                MenuItemKind::Command(id) => id,
                _ => 0,
            })
            .collect();
        // Starts-with first, then "contains" (reopen).
        assert_eq!(ids, vec![1, 2, 3]);
        assert_eq!(found[0].shortcut.as_deref(), Some("File"));

        // Matching a menu's title finds what is inside it.
        let zoom = search_results(&entries, "view");
        assert_eq!(zoom[0].label, "Zoom In");
        assert_eq!(zoom[0].shortcut.as_deref(), Some("View ▸ Zoom"));

        let none = search_results(&entries, "qqq");
        assert!(!none[0].enabled);
    }
}
