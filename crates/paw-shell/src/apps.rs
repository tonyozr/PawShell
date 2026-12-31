//! The Apps window: every installed app in one searchable grid, the ones
//! used most first, and the user's files, found by name. What is used and
//! found is the system's to tell
//! (`platform`); here it is put in order.
//!
//! Opened from the paw menu, or by tapping the Windows key in shell mode.
//! Typing filters at once (also when typed in the wrong keyboard layout:
//! "ntrcn" finds "текст", "сркщьу" finds "chrome"); arrows move, Enter
//! starts, Tab goes through the categories, Escape clears, then closes. The
//! list and its icons are cached and refreshed in the background, so the
//! window opens instantly. A right click has more: keep in the dock, show
//! in the folder, hide the app or a whole folder of the menu.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, RenderImage,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, div, hsla, img, point,
    prelude::FluentBuilder, px, size,
};
use paw_core::MenuItem;
use paw_core::catalog::{AppsConfig, Category, Hidden, Installed, Removal, folder_key};

use crate::apps_cache;
use crate::menu::{self, Placement};
use crate::platform::{self, ShellRole};
use crate::scrollbar::Scrollbar;
use crate::state::ShellState;
use crate::theme::ui_font;

const COLUMNS: usize = 7;
const CELL_W: f32 = 116.;
const CELL_H: f32 = 108.;
const ICON: f32 = 56.;
const PAD: f32 = 22.;
const HEADER: f32 = 58.;
const WIDTH: f32 = CELL_W * COLUMNS as f32 + PAD * 2.;
const HEIGHT: f32 = 640.;
/// Pixels fetched per icon; drawn at `ICON`, sharp up to 200% scaling.
const ICON_FETCH: u32 = 128;
/// How many files found are shown.
const FOUND_FILES: usize = 12;
/// Files are looked for once the typing pauses.
const TYPING_PAUSE: Duration = Duration::from_millis(120);

/// Installed apps and their icons, kept between openings.
pub struct Catalog {
    installed: Installed,
    icons: HashMap<PathBuf, Arc<RenderImage>>,
    refreshing: bool,
    /// All icons are to be read again once that is done.
    icons_outdated: bool,
}

thread_local! {
    static CATALOG: RefCell<Option<Entity<Catalog>>> = const { RefCell::new(None) };
    static STATE: RefCell<Option<Entity<ShellState>>> = const { RefCell::new(None) };
    static OPEN: RefCell<Option<WindowHandle<AppsView>>> = const { RefCell::new(None) };
}

fn catalog(cx: &mut App) -> Entity<Catalog> {
    if let Some(catalog) = CATALOG.with(|c| c.borrow().clone()) {
        return catalog;
    }
    let catalog = cx.new(|_| Catalog {
        installed: Installed::default(),
        icons: HashMap::new(),
        refreshing: false,
        icons_outdated: false,
    });
    CATALOG.with(|c| *c.borrow_mut() = Some(catalog.clone()));
    catalog
}

/// Has the apps and their icons ready ahead of the first opening: as they
/// were last time, then as they are now.
pub fn start(state: Entity<ShellState>, cx: &mut App) {
    STATE.with(|s| *s.borrow_mut() = Some(state));
    let catalog = catalog(cx);
    catalog.update(cx, |c, _| c.refreshing = true);
    cx.spawn(async move |cx| {
        let kept = cx.background_spawn(async { apps_cache::load() }).await;
        if let Some(installed) = kept {
            let targets = most_used_first(&installed);
            catalog.update(cx, |c, cx| {
                c.installed = installed;
                cx.notify();
            });
            load_icons(&catalog, targets, Icons::Kept, cx).await;
        }
        read(&catalog, Icons::Anew, cx).await;
    })
    .detach();
}

fn state() -> Option<Entity<ShellState>> {
    STATE.with(|s| s.borrow().clone())
}

fn config(cx: &App) -> AppsConfig {
    state().map_or_else(AppsConfig::default, |s| s.read(cx).config.apps.clone())
}

/// Re-reads the app list, then loads the icons still missing.
fn refresh(cx: &mut App) {
    let catalog = catalog(cx);
    if catalog.read(cx).refreshing {
        return;
    }
    catalog.update(cx, |c, _| c.refreshing = true);
    cx.spawn(async move |cx| read(&catalog, Icons::Missing, cx).await)
        .detach();
}

/// Reads all icons again: the theme changed, and some with it.
pub fn reload_icons(cx: &mut App) {
    // Not before `start`: that reads them.
    if state().is_none() {
        return;
    }
    let catalog = catalog(cx);
    if catalog.read(cx).refreshing {
        catalog.update(cx, |c, _| c.icons_outdated = true);
        return;
    }
    catalog.update(cx, |c, _| c.refreshing = true);
    cx.spawn(async move |cx| read(&catalog, Icons::Anew, cx).await)
        .detach();
}

/// Reads the app list from the system, and icons; keeps both for the next
/// start.
async fn read(catalog: &Entity<Catalog>, icons: Icons, cx: &mut gpui::AsyncApp) {
    let installed = cx
        .background_spawn(async {
            let installed = platform::installed_apps();
            apps_cache::save(&installed);
            installed
        })
        .await;
    let targets = most_used_first(&installed);
    catalog.update(cx, |c, cx| {
        c.installed = installed;
        cx.notify();
    });
    load_icons(catalog, targets, icons, cx).await;
    let again = catalog.update(cx, |c, _| {
        c.refreshing = false;
        std::mem::take(&mut c.icons_outdated)
    });
    if again {
        cx.update(reload_icons);
    }
}

/// In the order the window shows them, so do their icons come.
fn most_used_first(installed: &Installed) -> Vec<PathBuf> {
    let used = |target: &PathBuf| installed.usage.get(target).copied().unwrap_or(0.);
    let mut targets: Vec<PathBuf> = installed.apps.iter().map(|a| a.target.clone()).collect();
    targets.sort_by(|a, b| used(b).total_cmp(&used(a)));
    targets
}

/// Which icons to load.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Icons {
    /// Those of apps kept since last time.
    Kept,
    /// Those of all apps, from the system: they may have changed.
    Anew,
    /// Those of apps that are not there yet.
    Missing,
    /// The same of files, which are not kept.
    OfFiles,
}

impl Icons {
    /// The icon, if there is one to show that is not shown yet.
    fn load(self, target: &Path) -> Option<Arc<RenderImage>> {
        if self == Icons::Kept {
            return apps_cache::icon(target).and_then(paw_ui::render_image);
        }
        let icon = platform::file_icon(target, ICON_FETCH)?;
        let changed = self == Icons::OfFiles || apps_cache::save_icon(target, &icon);
        (changed || self == Icons::Missing)
            .then(|| paw_ui::render_image(icon))
            .flatten()
    }
}

async fn load_icons(
    catalog: &Entity<Catalog>,
    mut targets: Vec<PathBuf>,
    icons: Icons,
    cx: &mut gpui::AsyncApp,
) {
    if icons != Icons::Anew {
        catalog.update(cx, |c, _| targets.retain(|t| !c.icons.contains_key(t)));
    }
    // A few loaders side by side: shell icon extraction is mostly
    // waiting on disk and COM.
    const LOADERS: usize = 4;
    let loaders = (0..LOADERS).map(|n| {
        let mine: Vec<PathBuf> = targets.iter().skip(n).step_by(LOADERS).cloned().collect();
        let catalog = catalog.clone();
        let cx = cx.clone();
        async move {
            for chunk in mine.chunks(12) {
                let chunk = chunk.to_vec();
                let loaded = cx
                    .background_spawn(async move {
                        chunk
                            .into_iter()
                            // Without an icon: asked again next time.
                            .filter_map(|target| {
                                let icon = icons.load(&target)?;
                                Some((target, icon))
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                if loaded.is_empty() {
                    continue;
                }
                catalog.update(&mut cx.clone(), |c, cx| {
                    c.icons.extend(loaded);
                    cx.notify();
                });
            }
        }
    });
    futures::future::join_all(loaders).await;
}

/// Opens the Apps window, or closes it if it is open.
pub fn toggle(cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| o.borrow_mut().take())
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        return;
    }
    open(cx);
}

/// Closes it; false when it is not open.
pub fn close(cx: &mut App) -> bool {
    OPEN.with(|o| o.borrow_mut().take()).is_some_and(|handle| {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    })
}

fn open(cx: &mut App) {
    open_with_query(String::new(), cx);
}

pub fn open_with_query(query: String, cx: &mut App) {
    let catalog = catalog(cx);
    refresh(cx);
    let Some(display) = crate::screens::here(cx) else {
        return;
    };
    let screen = display.bounds();
    let window_size = size(px(WIDTH), px(HEIGHT).min(screen.size.height - px(80.)));
    let origin = point(
        screen.origin.x + (screen.size.width - window_size.width) / 2.,
        screen.origin.y + (screen.size.height - window_size.height) * 0.42,
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: window_size,
            })),
            titlebar: None,
            focus: true,
            show: true,
            kind: display.panel(ShellRole::Menu, origin),
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("pawshell".into()),
            ..Default::default()
        },
        move |window, cx| {
            // Same window behaviour as a menu: on top, takes the keyboard.
            platform::apply_role(platform::native_handle(window), ShellRole::Menu);
            window.activate_window();
            cx.new(|cx| {
                let mut view = AppsView::new(catalog, window, cx);
                view.set_query(query, cx);
                view
            })
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Apps window: {err:#}"),
    })
    .detach();
}

/// Which apps are listed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Filter {
    All,
    Of(Category),
    /// Those nothing tells the kind of.
    Other,
}

impl Filter {
    fn name(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Of(category) => category.name(),
            Filter::Other => "Other",
        }
    }

    fn takes(self, category: Option<Category>) -> bool {
        match self {
            Filter::All => true,
            Filter::Of(wanted) => category == Some(wanted),
            Filter::Other => category.is_none(),
        }
    }
}

/// An app or a file in the window.
#[derive(Clone)]
struct Item {
    name: String,
    target: PathBuf,
    is_file: bool,
    /// Shown only because hidden ones are.
    hidden: Option<Hidden>,
}

pub struct AppsView {
    catalog: Entity<Catalog>,
    query: String,
    filter: Filter,
    show_hidden: bool,
    selected: usize,
    /// How much apps were used as the window opened: they do not change
    /// places under the pointer when the list is read again.
    usage: HashMap<PathBuf, f32>,
    /// Files found, for a query that may be a little older than ours.
    found: Vec<PathBuf>,
    searching: Option<Task<()>>,
    /// A right click's menu is open: it has the keyboard, and the window
    /// stays nevertheless.
    menu_open: bool,
    /// The press now down only closed that menu.
    dismissed: bool,
    /// The file under the pointer, by its place in the list: what it is
    /// and where.
    told: Option<(usize, SharedString)>,
    focus: FocusHandle,
    scrollbar: Entity<Scrollbar>,
    /// A press on an app (where, window coordinates): moved far enough,
    /// the app is picked up and can be dropped on the dock.
    press: Option<(Item, f32, f32)>,
    dragging: bool,
}

impl AppsView {
    fn new(catalog: Entity<Catalog>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&catalog, |view, _, cx| {
            view.keep_usage(cx);
            cx.notify();
        })
        .detach();
        if let Some(state) = state() {
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
        }
        // Clicking elsewhere closes it, like a menu.
        cx.observe_window_activation(window, |view, window, _| {
            if !window.is_window_active() && !view.menu_open {
                window.remove_window();
            }
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = AppsView {
            catalog,
            query: String::new(),
            filter: Filter::All,
            show_hidden: false,
            selected: 0,
            usage: HashMap::new(),
            found: Vec::new(),
            searching: None,
            menu_open: false,
            dismissed: false,
            told: None,
            focus,
            scrollbar: Scrollbar::new(PAD, cx),
            press: None,
            dragging: false,
        };
        view.keep_usage(cx);
        view
    }

    fn keep_usage(&mut self, cx: &App) {
        if self.usage.is_empty() && config(cx).frequent {
            self.usage = self.catalog.read(cx).installed.usage.clone();
        }
    }

    /// The apps not hidden (or all, when those are shown).
    fn apps(&self, cx: &App) -> Vec<Item> {
        let config = config(cx);
        let installed = &self.catalog.read(cx).installed;
        (installed.apps.iter())
            .filter_map(|app| {
                let folders = installed.folders.get(&app.target);
                let hidden = config.is_hidden(&app.target, folders.map_or(&[], Vec::as_slice));
                (hidden.is_none() || self.show_hidden).then(|| Item {
                    name: app.name.clone(),
                    target: app.target.clone(),
                    is_file: false,
                    hidden,
                })
            })
            .collect()
    }

    /// What the window shows: one list, only its order changes. The apps
    /// used more come first, of those that match a query as well; files
    /// found follow the apps, so that what they join does not move.
    fn items(&self, cx: &App) -> Vec<Item> {
        let categories = &self.catalog.read(cx).installed.categories;
        let query = self.query.trim().to_lowercase();
        let alternate = switch_layout(&query);
        let matches = |name: &str| {
            if query.is_empty() {
                return Some(0);
            }
            let name = name.to_lowercase();
            rank(&name, &query)
                .into_iter()
                .chain(alternate.as_deref().and_then(|alt| rank(&name, alt)))
                .min()
        };
        let used = |item: &Item| self.usage.get(&item.target).copied().unwrap_or(0.);
        let mut apps: Vec<(u8, Item)> = (self.apps(cx).into_iter())
            .filter(|a| self.filter.takes(categories.get(&a.target).copied()))
            .filter_map(|app| Some((matches(&app.name)?, app)))
            .collect();
        // Stable: by name otherwise, as they come.
        apps.sort_by(|(a_rank, a), (b_rank, b)| {
            (a_rank.cmp(b_rank)).then_with(|| used(b).total_cmp(&used(a)))
        });
        let mut files: Vec<(u8, Item)> = Vec::new();
        if self.filter == Filter::All {
            files = (self.found.iter())
                .map(|f| file_item(f))
                .filter_map(|f| Some((matches(&f.name)?, f)))
                .collect();
            files.sort_by_key(|(rank, _)| *rank);
            files.truncate(FOUND_FILES);
        }
        apps.into_iter()
            .chain(files)
            .map(|(_, item)| item)
            .collect()
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        self.back_to_top(cx);
        let query = self.query.trim().to_lowercase();
        // One letter finds everything.
        if query.chars().count() < 2 || !config(cx).files {
            self.searching = None;
            self.found.clear();
            return;
        }
        let catalog = self.catalog.clone();
        // Typing on drops the search before it began.
        self.searching = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_PAUSE).await;
            let queries: Vec<String> = switch_layout(&query).into_iter().chain([query]).collect();
            let mut found = cx
                .background_spawn(async move { platform::find_files(&queries, FOUND_FILES * 4) })
                .await;
            let mut seen = std::collections::HashSet::new();
            found.retain(|f| seen.insert(f.clone()));
            let shown = this.update(cx, |this, cx| {
                this.found = found;
                this.searching = None;
                cx.notify();
                (this.items(cx).into_iter())
                    .filter(|i| i.is_file)
                    .map(|i| i.target)
                    .collect::<Vec<_>>()
            });
            if let Ok(shown) = shown {
                let mut cx = cx.clone();
                cx.clone()
                    .spawn(async move |_| {
                        load_icons(&catalog, shown, Icons::OfFiles, &mut cx).await
                    })
                    .detach();
            }
        }));
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.back_to_top(cx);
        cx.notify();
    }

    fn back_to_top(&mut self, cx: &App) {
        self.selected = 0;
        self.told = None;
        self.scrollbar.read(cx).handle().scroll_to_item(0);
    }

    /// The filters that would show something.
    fn filters(&self, cx: &App) -> Vec<Filter> {
        let categories = &self.catalog.read(cx).installed.categories;
        let there: Vec<Option<Category>> = (self.apps(cx).iter())
            .map(|a| categories.get(&a.target).copied())
            .collect();
        let of: Vec<Filter> = (Category::ALL.into_iter())
            .filter(|c| there.contains(&Some(*c)))
            .map(Filter::Of)
            .collect();
        if of.is_empty() {
            return of;
        }
        let other = there.contains(&None).then_some(Filter::Other);
        [Filter::All].into_iter().chain(of).chain(other).collect()
    }

    /// The pointer moved with the button down (anywhere: the window holds
    /// the pointer). `at`: window coordinates.
    fn drag_move(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let screen = window.bounds().origin + at;
        if self.dragging {
            crate::drag::move_to(screen, cx);
            return;
        }
        let Some((app, x0, y0)) = self.press.clone().filter(|(i, _, _)| !i.is_file) else {
            return;
        };
        if (f32::from(at.x) - x0).hypot(f32::from(at.y) - y0) < 6. {
            return;
        }
        self.dragging = true;
        self.press = None;
        let icon = self.catalog.read(cx).icons.get(&app.target).cloned();
        crate::drag::start(
            crate::drag::Payload::App {
                name: app.name.clone(),
                target: app.target.clone(),
            },
            icon,
            screen,
            cx,
        );
        cx.notify();
    }

    /// Let go: dropped on the dock, the app is pinned there (and this
    /// window, its job done, goes).
    fn drag_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.press = None;
        if !self.dragging {
            return;
        }
        self.dragging = false;
        if crate::drag::finish(cx) {
            window.remove_window();
        }
    }

    fn launch(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        platform::open_path(&item.target);
        window.remove_window();
        // Counted by then, for the next opening.
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            cx.update(refresh);
        })
        .detach();
    }

    fn select(&mut self, index: usize, count: usize, cx: &mut Context<Self>) {
        if count == 0 {
            return;
        }
        self.selected = index.min(count - 1);
        self.scrollbar
            .read(cx)
            .handle()
            .scroll_to_item(self.selected / COLUMNS);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let items = self.items(cx);
        let count = items.len();
        let selected = self.selected.min(count.saturating_sub(1));
        match keystroke.key.as_str() {
            "escape" => {
                if !self.query.is_empty() {
                    self.set_query(String::new(), cx);
                } else if self.filter != Filter::All {
                    self.set_filter(Filter::All, cx);
                } else {
                    window.remove_window();
                }
            }
            "enter" => {
                if let Some(item) = items.get(selected).cloned() {
                    self.launch(&item, window, cx);
                }
                return;
            }
            "tab" => {
                let filters = self.filters(cx);
                if filters.is_empty() {
                    return;
                }
                let at = filters.iter().position(|f| *f == self.filter).unwrap_or(0);
                let step = if modifiers.shift {
                    filters.len() - 1
                } else {
                    1
                };
                self.set_filter(filters[(at + step) % filters.len()], cx);
            }
            "backspace" => {
                let mut query = self.query.clone();
                if modifiers.control {
                    query.clear();
                } else {
                    query.pop();
                }
                self.set_query(query, cx);
            }
            "left" => self.select(selected.saturating_sub(1), count, cx),
            "right" => self.select(selected + 1, count, cx),
            "up" => self.select(selected.checked_sub(COLUMNS).unwrap_or(selected), count, cx),
            "down" => self.select(selected + COLUMNS, count, cx),
            "home" => self.select(0, count, cx),
            "end" => self.select(count, count, cx),
            _ => {
                let typed = keystroke
                    .key_char
                    .as_ref()
                    .filter(|_| !modifiers.control && !modifiers.alt && !modifiers.platform);
                match typed {
                    Some(text) if !text.chars().any(char::is_control) => {
                        self.set_query(format!("{}{text}", self.query), cx);
                    }
                    _ => return,
                }
            }
        }
        cx.notify();
    }

    /// Folders of the menu an app can be hidden with, the innermost first:
    /// the key, and how many apps (none that has only this one).
    fn folders_of(&self, target: &Path, cx: &App) -> Vec<(String, usize)> {
        let folders = &self.catalog.read(cx).installed.folders;
        let Some(path) = folders.get(target) else {
            return Vec::new();
        };
        let shown = self.apps(cx);
        (1..=path.len())
            .rev()
            .map(|depth| {
                let within = |a: &&Item| {
                    a.hidden.is_none()
                        && (folders.get(&a.target)).is_some_and(|f| f.starts_with(&path[..depth]))
                };
                (
                    folder_key(&path[..depth]),
                    shown.iter().filter(within).count(),
                )
            })
            .filter(|(_, count)| *count > 1)
            .collect()
    }

    fn show_menu(
        &mut self,
        item: Item,
        index: usize,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = state() else {
            return;
        };
        enum Action {
            Open,
            Elevated,
            Pin,
            Unpin(usize),
            Reveal(PathBuf),
            Properties(PathBuf),
            CopyPath,
            HideApp(bool),
            HideFolder(String, bool),
            Uninstall(Removal),
        }
        self.selected = index;
        let mut actions = Vec::new();
        let mut row = |label: String, action: Action| {
            actions.push(action);
            MenuItem::command(label, actions.len() as u64 - 1)
        };
        // Held down, Alt has the app's own files instead: what it is, and
        // where its shortcut is and leads.
        let shortcut = if item.is_file {
            None
        } else {
            (self.catalog.read(cx).installed.shortcuts)
                .get(&item.target)
                .cloned()
        };
        let about = match &shortcut {
            Some(shortcut) => shortcut.clone(),
            None if item.is_file => item.target.clone(),
            None => platform::file_of_app(&item.target),
        };
        let open = row("Open".into(), Action::Open);
        let mut items = vec![open.alternate(row("Properties".into(), Action::Properties(about)))];
        if item.is_file {
            items.push(row(
                "Show in Folder".into(),
                Action::Reveal(item.target.clone()),
            ));
            items.push(row("Copy Path".into(), Action::CopyPath));
        } else {
            let program = platform::program_of_app(&item.target);
            if platform::ELEVATES && program.is_some() {
                items.push(row("Run as Administrator".into(), Action::Elevated));
            }
            items.push(MenuItem::separator());
            items.push(match state.read(cx).pin_of_entry(&item.target) {
                Some(pin) => row("Remove from Dock".into(), Action::Unpin(pin)),
                None => row("Keep in Dock".into(), Action::Pin),
            });
            if let Some(file) = program.clone().or_else(|| shortcut.clone()) {
                let mut show = row("Show in Folder".into(), Action::Reveal(file));
                if let (Some(_), Some(shortcut)) = (program, shortcut) {
                    show = show.alternate(row("Show Shortcut".into(), Action::Reveal(shortcut)));
                }
                items.push(show);
            }
            items.push(MenuItem::separator());
            match &item.hidden {
                Some(Hidden::App) => items.push(row("Unhide App".into(), Action::HideApp(false))),
                Some(Hidden::Folder(key)) => items.push(row(
                    format!("Unhide “{}”", shown_folder(key)),
                    Action::HideFolder(key.clone(), false),
                )),
                None => {
                    let folders = self.folders_of(&item.target, cx);
                    let mut hide = vec![row("Hide App".into(), Action::HideApp(true))];
                    for (key, count) in folders {
                        hide.push(row(
                            format!("All of “{}” ({count} apps)", shown_folder(&key)),
                            Action::HideFolder(key, true),
                        ));
                    }
                    if hide.len() == 1 {
                        items.append(&mut hide);
                    } else {
                        hide[0].label = "This App".into();
                        items.push(MenuItem::submenu("Hide", hide));
                    }
                }
            }
            // Held to be chosen, as what cannot be taken back is. It says
            // what goes: that may be more than this app.
            let removals = &self.catalog.read(cx).installed.removals;
            if let Some(removal) = removals.get(&item.target) {
                let label = match removals.values().filter(|r| *r == removal).count() {
                    1 => format!("Uninstall “{}”", removal.name),
                    apps => format!("Uninstall “{}” ({apps} apps)", removal.name),
                };
                items.push(row(label, Action::Uninstall(removal.clone())).hold());
            }
        }

        self.menu_open = true;
        self.press = None;
        let own = window.window_handle();
        let (chosen, closed) = (cx.entity().downgrade(), cx.entity().downgrade());
        menu::close_all(cx);
        menu::open(
            items,
            Placement::Below(window.bounds().origin + at),
            move |id, cx| {
                let Some(action) = actions.into_iter().nth(id as usize) else {
                    return;
                };
                // The ones that lead out of the window close it.
                let mut leave = true;
                match action {
                    Action::Open => {
                        let _ = own.update(cx, |_, window, cx| {
                            chosen.update(cx, |view, cx| view.launch(&item, window, cx))
                        });
                        return;
                    }
                    Action::Elevated => platform::launch_elevated(&item.target, &[]),
                    Action::Reveal(path) => cx.reveal_path(&path),
                    Action::Properties(path) => platform::show_properties(path),
                    Action::Uninstall(removal) => uninstall(removal, cx),
                    Action::CopyPath => {
                        leave = false;
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            item.target.to_string_lossy().into_owned(),
                        ))
                    }
                    Action::Pin => {
                        leave = false;
                        state.update(cx, |s, cx| {
                            let last = s.config.dock.pinned.len();
                            s.pin_entry(&item.name, &item.target, last, cx);
                        })
                    }
                    Action::Unpin(pin) => {
                        leave = false;
                        state.update(cx, |s, cx| s.unpin(pin, cx))
                    }
                    Action::HideApp(hide) => {
                        leave = false;
                        state.update(cx, |s, cx| {
                            s.edit_apps(|a| a.set_app_hidden(&item.target, hide), cx)
                        })
                    }
                    Action::HideFolder(key, hide) => {
                        leave = false;
                        state.update(cx, |s, cx| {
                            s.edit_apps(|a| a.set_folder_hidden(&key, hide), cx)
                        })
                    }
                }
                let _ = own.update(cx, |_, window, _| match leave {
                    true => window.remove_window(),
                    false => window.activate_window(),
                });
            },
            move |cx| {
                // Closed by a click elsewhere, the menu takes the window
                // with it; else the keyboard comes back here.
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let _ = own.update(cx, |_, window, cx| {
                        let _ = closed.update(cx, |view, _| view.menu_open = menu::any_open());
                        if !window.is_window_active() && !menu::any_open() {
                            window.remove_window();
                        }
                    });
                })
                .detach();
            },
            cx,
        );
        cx.notify();
    }

    /// The categories under the search field.
    fn render_filters(&self, c: &Colors, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let filters = self.filters(cx);
        (!filters.is_empty()).then(|| {
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .gap(px(6.))
                .px(px(PAD))
                .pb(px(12.))
                .text_size(px(12.))
                .children(filters.into_iter().map(|filter| {
                    let on = filter == self.filter;
                    div()
                        .id(filter.name())
                        .px(px(11.))
                        .py(px(4.))
                        .rounded_full()
                        .bg(if on { c.text } else { c.hover })
                        .text_color(if on { c.on_text } else { c.text })
                        .when(!on, |d| d.hover(|s| s.bg(c.selected)))
                        .child(filter.name())
                        .on_click(cx.listener(move |view, _, _, cx| view.set_filter(filter, cx)))
                }))
        })
    }

    fn render_item(
        &self,
        item: &Item,
        index: usize,
        selected: bool,
        c: &Colors,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let icon = self.catalog.read(cx).icons.get(&item.target).cloned();
        let picture = match icon {
            // A program with only a small icon: kept small, on a plate,
            // rather than blown up.
            Some(icon) if (icon.size(0).width.0 as f32) < ICON_FETCH as f32 * 0.6 => {
                let small = (icon.size(0).width.0 as f32 / window.scale_factor()).min(ICON * 0.6);
                div()
                    .size(px(ICON))
                    .flex_none()
                    .rounded(px(ICON * 0.225))
                    .bg(c.line)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(img(icon).size(px(small)))
                    .into_any_element()
            }
            Some(icon) => img(icon).size(px(ICON)).flex_none().into_any_element(),
            None => div()
                .size(px(ICON))
                .flex_none()
                .rounded(px(ICON * 0.22))
                .bg(c.line)
                .into_any_element(),
        };
        let name: SharedString = item.name.clone().into();
        let place = item.is_file.then(|| {
            let folder = item.target.parent().map(shown_dir).unwrap_or_default();
            SharedString::from(folder)
        });
        let cell = div()
            .id(("app", index))
            .w(px(CELL_W))
            .h(px(CELL_H))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .px(px(4.))
            .rounded(px(14.))
            .when(selected, |d| d.bg(c.selected))
            .when(item.hidden.is_some(), |d| d.opacity(0.45))
            .hover(|s| s.bg(c.hover))
            .child(picture)
            .child(
                div()
                    .w_full()
                    .text_size(px(12.))
                    .text_center()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(name.clone()),
            )
            // A file's name says little without its place, and may not fit.
            .on_hover(cx.listener(move |view, over: &bool, _, cx| {
                let told = place.as_ref().map(|p| format!("{name} — {p}").into());
                match over {
                    true => view.told = told.map(|t| (index, t)),
                    false if view.told.as_ref().is_some_and(|(i, _)| *i == index) => {
                        view.told = None
                    }
                    false => {}
                }
                cx.notify();
            }));
        let (pressed, clicked, asked) = (item.clone(), item.clone(), item.clone());
        cell.on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                view.dismissed = view.menu_open;
                if view.dismissed {
                    menu::close_all(cx);
                    return;
                }
                let p = event.position;
                view.press = Some((pressed.clone(), f32::from(p.x), f32::from(p.y)));
                // Drawn again: with the window-wide move listener.
                cx.notify();
            }),
        )
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                view.show_menu(asked.clone(), index, event.position, window, cx)
            }),
        )
        .on_click(cx.listener(move |view, _, window, cx| {
            // Picked up and moved, or closing a menu: not a click.
            if !view.dragging && !std::mem::take(&mut view.dismissed) {
                view.launch(&clicked, window, cx)
            }
        }))
    }
}

fn uninstall(removal: Removal, cx: &mut App) {
    cx.spawn(async move |cx| {
        let name = removal.name.clone();
        let done = cx
            .background_spawn(async move { platform::uninstall(&removal) })
            .await;
        cx.update(|cx| match done {
            Ok(()) => refresh(cx),
            Err(err) => {
                log::warn!("uninstalling {name}: {err:#}");
                crate::notify::show(
                    paw_core::Notification {
                        buttons: Vec::new(),
                        app: "Apps".into(),
                        title: format!("“{name}” was not uninstalled"),
                        body: format!("{err}"),
                        icon: None,
                        target: paw_core::NotificationTarget::None,
                    },
                    cx,
                );
            }
        });
    })
    .detach();
}

fn file_item(path: &Path) -> Item {
    Item {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        target: path.to_path_buf(),
        is_file: true,
        hidden: None,
    }
}

/// A folder of the menu as it is read: `Kits ▸ Tools`.
fn shown_folder(key: &str) -> String {
    key.replace('/', " ▸ ")
}

/// A folder of the disk, shorter within the user's own.
fn shown_dir(dir: &Path) -> String {
    match dirs::home_dir().and_then(|home| Some(dir.strip_prefix(home).ok()?.to_path_buf())) {
        Some(inside) if inside.as_os_str().is_empty() => "~".into(),
        Some(inside) => Path::new("~").join(inside).display().to_string(),
        None => dir.display().to_string(),
    }
}

/// 0: name starts with the query; 1: a word does; 2: contains it;
/// 3: its letters appear in order ("vsc" → "Visual Studio Code").
fn rank(name: &str, query: &str) -> Option<u8> {
    if name.starts_with(query) {
        Some(0)
    } else if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.starts_with(query))
    {
        Some(1)
    } else if name.contains(query) {
        Some(2)
    } else {
        // Letters in order, starting at a word start: "vsc" finds "Visual
        // Studio Code", but random letters scattered in long names do not.
        let query: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).collect();
        let first = *query.first()?;
        let starts = name.char_indices().filter(|&(i, c)| {
            c == first && (i == 0 || !name[..i].ends_with(char::is_alphanumeric))
        });
        starts
            .into_iter()
            .any(|(i, _)| {
                let mut letters = name[i..].chars();
                query.iter().all(|q| letters.any(|c| c == *q))
            })
            .then_some(3)
    }
}

/// The query as if typed with the other layout (ЙЦУКЕН ↔ QWERTY).
pub(crate) fn switch_layout(query: &str) -> Option<String> {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    let en: Vec<char> = EN.chars().collect();
    let ru: Vec<char> = RU.chars().collect();
    let switched: String = query
        .chars()
        .map(|c| {
            if let Some(i) = en.iter().position(|&e| e == c) {
                ru[i]
            } else if let Some(i) = ru.iter().position(|&r| r == c) {
                en[i]
            } else {
                c
            }
        })
        .collect();
    (switched != query).then_some(switched)
}

struct Colors {
    tint: Hsla,
    text: Hsla,
    dim: Hsla,
    line: Hsla,
    selected: Hsla,
    hover: Hsla,
    /// On a plate of `text`.
    on_text: Hsla,
}

fn colors(appearance: WindowAppearance) -> Colors {
    if matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    ) {
        Colors {
            tint: hsla(0., 0., 0.10, 0.55),
            text: hsla(0., 0., 1., 0.95),
            dim: hsla(0., 0., 1., 0.5),
            line: hsla(0., 0., 1., 0.12),
            selected: hsla(0., 0., 1., 0.20),
            hover: hsla(0., 0., 1., 0.10),
            on_text: hsla(0., 0., 0.08, 1.),
        }
    } else {
        Colors {
            tint: hsla(0., 0., 0.98, 0.55),
            text: hsla(0., 0., 0.08, 0.92),
            dim: hsla(0., 0., 0.08, 0.45),
            line: hsla(0., 0., 0., 0.10),
            selected: hsla(0., 0., 0., 0.10),
            hover: hsla(0., 0., 0., 0.05),
            on_text: hsla(0., 0., 1., 1.),
        }
    }
}

impl Render for AppsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(crate::theme::appearance(window));
        let items = self.items(cx);
        let selected = self.selected.min(items.len().saturating_sub(1));
        // The file under the pointer, else the one the keyboard is at.
        let told = (self.told.as_ref().map(|(_, told)| told.clone())).or_else(|| {
            let item = items.get(selected).filter(|i| i.is_file)?;
            Some(item.target.parent().map(shown_dir)?.into())
        });
        let total = self.catalog.read(cx).installed.apps.len();
        let hidden = {
            let config = config(cx);
            let installed = &self.catalog.read(cx).installed;
            (installed.apps.iter())
                .filter(|a| {
                    let folders = installed.folders.get(&a.target);
                    (config.is_hidden(&a.target, folders.map_or(&[], Vec::as_slice))).is_some()
                })
                .count()
        };

        let search: SharedString = if self.query.is_empty() {
            if config(cx).files {
                "Search apps and files".into()
            } else {
                "Search apps".into()
            }
        } else {
            self.query.clone().into()
        };
        let header = div()
            .h(px(HEADER))
            .flex_none()
            .px(px(PAD))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(img(paw_ui::paw(0, 22., window)).size(px(22.)))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .text_size(px(22.))
                    .when(self.query.is_empty(), |d| {
                        d.child(div().w(px(2.)).h(px(24.)).mr(px(4.)).bg(c.text))
                            .child(div().text_color(c.dim).child(search.clone()))
                    })
                    .when(!self.query.is_empty(), |d| {
                        d.child(search.clone())
                            .child(div().w(px(2.)).h(px(24.)).ml(px(1.)).bg(c.text))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(c.dim)
                    .child(match &told {
                        Some(told) => div()
                            .max_w(px(WIDTH * 0.5))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(told.clone()),
                        None => div().child(format!("{} apps", total - hidden)),
                    })
                    .when(hidden > 0 && told.is_none(), |d| {
                        let label = match self.show_hidden {
                            true => "Done".to_string(),
                            false => format!("{hidden} hidden"),
                        };
                        d.child(
                            div()
                                .id("hidden")
                                .cursor_pointer()
                                .hover(|s| s.text_color(c.text))
                                .child(label)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.show_hidden = !view.show_hidden;
                                    view.set_filter(view.filter, cx);
                                })),
                        )
                    }),
            );

        let mut grid = div()
            .id("apps-grid")
            .track_scroll(self.scrollbar.read(cx).handle())
            .flex_1()
            .overflow_y_scroll()
            .px(px(PAD))
            .py(px(10.))
            .flex()
            .flex_col();
        for (row, chunk) in items.chunks(COLUMNS).enumerate() {
            let mut line = div().flex().flex_none().h(px(CELL_H));
            for (col, item) in chunk.iter().enumerate() {
                let index = row * COLUMNS + col;
                line = line.child(self.render_item(item, index, index == selected, &c, window, cx));
            }
            grid = grid.child(line);
        }
        if items.is_empty() {
            grid = grid.child(
                div()
                    .pt(px(60.))
                    .flex()
                    .justify_center()
                    .text_color(c.dim)
                    .child(if total == 0 {
                        "Loading…".to_string()
                    } else if self.searching.is_some() {
                        "Searching…".to_string()
                    } else if self.query.is_empty() {
                        "No apps here".to_string()
                    } else {
                        format!("Nothing matches “{}”", self.query)
                    }),
            );
        }
        let filters = self.render_filters(&c, cx);

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .font_family(ui_font())
            .text_color(c.text)
            .relative()
            .overflow_hidden()
            .child(crate::frost::see_through_layer(
                window,
                cx,
                crate::frost::PANEL_GLASS,
            ))
            .child(div().absolute().size_full().bg(c.tint))
            .child(header.font_weight(FontWeight::NORMAL))
            .children(filters)
            .child(div().h(px(1.)).mx(px(PAD)).bg(c.line))
            .child(grid)
            .child(self.scrollbar.clone())
            // Pressed or dragging, the window holds the pointer: moves
            // outside it come too, but only to a window-wide listener.
            .when(self.press.is_some() || self.dragging, |d| {
                let view = cx.entity();
                d.child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let view = view.clone();
                            window.on_mouse_event(
                                move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                                    if phase != gpui::DispatchPhase::Bubble
                                        || event.pressed_button != Some(gpui::MouseButton::Left)
                                    {
                                        return;
                                    }
                                    view.update(cx, |this, cx| {
                                        this.drag_move(event.position, window, cx);
                                    });
                                },
                            );
                        },
                    )
                    .absolute()
                    .size_full(),
                )
            })
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| view.drag_release(window, cx)),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|view, _, window, cx| view.drag_release(window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking() {
        assert_eq!(rank("chrome", "chr"), Some(0));
        assert_eq!(rank("google chrome", "chr"), Some(1));
        assert_eq!(rank("notepad++", "pad"), Some(2));
        assert_eq!(rank("visual studio code", "vsc"), Some(3));
        assert_eq!(rank("calculator", "xyz"), None);
        assert_eq!(rank("диагностика соединения", "chrome"), None);
        assert_eq!(rank("some app", "omp"), None);
    }

    #[test]
    fn wrong_layout() {
        assert_eq!(switch_layout("сркщьу").as_deref(), Some("chrome"));
        assert_eq!(switch_layout("ntrcn").as_deref(), Some("текст"));
        assert_eq!(switch_layout("123"), None);
    }
}
