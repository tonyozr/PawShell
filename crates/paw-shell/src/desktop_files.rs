//! GPUI compositor for paw-desktopfiles. Only XIDs travel over the child's
//! pipe. Read the corresponding properties on the same display as dockapps.
mod drops;
mod names;
pub use drops::receive;

use crate::{
    menu::{self, Placement},
    motion::{Feel, Springs},
    platform,
    state::ShellState,
    theme,
};
use gpui::{Window, prelude::*, *};
use paw_core::{IconData, MenuItem, widgets::Rect};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Instant,
};

#[derive(Clone)]
struct Entry {
    hidden: bool,
    is_volume: bool,
    is_folder: bool,
    path: PathBuf,
    label: String,
    image: Option<Arc<RenderImage>>,
    photo: bool,
    ratio: f32,
}

#[cfg(unix)]
type Icon = (u32, u32, Vec<u32>);

#[cfg(unix)]
fn xorg(ids: &[u32]) -> anyhow::Result<Vec<(String, Option<Icon>)>> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    let (conn, _) = x11rb::connect(None)?;
    let title = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    let icon = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;
    let mut list = Vec::new();
    for &id in ids {
        let name = conn
            .get_property(false, id, title, AtomEnum::ANY, 0, 16384)?
            .reply()?
            .value;
        let reply = conn
            .get_property(false, id, icon, AtomEnum::CARDINAL, 0, 16386)?
            .reply()?;
        let image = reply
            .value32()
            .and_then(|mut data| Some((data.next()?, data.next()?, data.collect())));
        list.push((String::from_utf8(name)?, image));
    }
    Ok(list)
}

fn read_items(ids: &[u32]) -> anyhow::Result<Vec<Entry>> {
    let list: Vec<_> = if let Some(server) = crate::xtray::server() {
        ids.iter()
            .filter_map(|&id| Some((server.toplevel(id)?.title, server.window_icon(id))))
            .collect()
    } else {
        #[cfg(unix)]
        {
            xorg(ids)?
        }
        #[cfg(windows)]
        anyhow::bail!("No X server")
    };
    Ok(list
        .into_iter()
        .filter_map(|(name, icon)| {
            let (kind, path) = name.split_once('\n')?;
            let hidden = kind.starts_with("hidden:");
            let kind = kind.strip_prefix("hidden:").unwrap_or(kind);
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return None;
            }
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| {
                    let drive = match kind {
                        "optical" => "CD/DVD",
                        "network" => "Network",
                        "external" => "External",
                        _ => "Disk",
                    };
                    format!("{drive} {}", path.display())
                });
            let photo = icon.is_some();
            let data = icon
                .and_then(|(width, height, pixels)| {
                    if !(1..=128).contains(&width)
                        || !(1..=128).contains(&height)
                        || pixels.len() != (width * height) as usize
                    {
                        return None;
                    }
                    Some(IconData {
                        width,
                        height,
                        bgra: pixels.into_iter().flat_map(u32::to_le_bytes).collect(),
                    })
                })
                .or_else(|| platform::file_icon(&path, 64));
            let ratio = data
                .as_ref()
                .map_or(1., |d| d.width as f32 / d.height.max(1) as f32);
            Some(Entry {
                hidden,
                is_folder: kind == "folders",
                is_volume: !matches!(kind, "files" | "folders"),
                path,
                label,
                image: data.and_then(paw_ui::render_image),
                photo,
                ratio,
            })
        })
        .collect())
}

#[derive(Default)]
struct Files {
    child: Option<Child>,
    reader: Option<Task<()>>,
    items: Vec<Entry>,
    selected: Option<PathBuf>,
    opening: Option<(PathBuf, Instant)>,
    hovered: Option<PathBuf>,
    grab: Option<Grab>,
    transfers: HashMap<PathBuf, Transfer>,
    arrivals: HashMap<PathBuf, ([u32; 2], Instant)>,
    external: Option<Point<Pixels>>,
}
impl Global for Files {}
pub fn deselect(cx: &mut App) {
    if cx.global_mut::<Files>().selected.take().is_some() {
        cx.refresh_windows()
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn running(cx: &App) -> bool {
    cx.try_global::<Files>().is_some_and(|f| f.child.is_some())
}

// Use a complete companion snapshot, never the transient animation tiles.
fn retain_visible(
    positions: &mut BTreeMap<String, [u32; 2]>,
    visible: &HashSet<&std::path::Path>,
) -> bool {
    let before = positions.len();
    positions.retain(|path, _| visible.contains(std::path::Path::new(path)));
    before != positions.len()
}

fn sync_positions(state: &Entity<ShellState>, items: &[Entry], cx: &mut App) {
    let visible: HashSet<_> = items.iter().map(|e| e.path.as_path()).collect();
    let files = cx.global_mut::<Files>();
    files
        .transfers
        .retain(|path, t| !t.finished || visible.contains(path.as_path()));
    let cancelled = files
        .grab
        .as_ref()
        .is_some_and(|g| !visible.contains(g.path.as_path()));
    if cancelled {
        files.grab = None;
    }
    files.selected = files
        .selected
        .take()
        .filter(|p| visible.contains(p.as_path()));
    files.hovered = files
        .hovered
        .take()
        .filter(|p| visible.contains(p.as_path()));
    if cancelled {
        crate::dock::file_hover(None, false, cx);
    }
    state.update(cx, |shell, cx| {
        if retain_visible(&mut shell.config.desktop.file_positions, &visible) {
            if let Err(err) = shell.config.save() {
                log::warn!("Desktop Files: {err:#}");
            }
            cx.notify();
        }
    });
}

pub fn start(state: Entity<ShellState>, cx: &mut App) {
    let mut files = Files::default();
    if state.read(cx).config.desktop.show_files && cx.has_global::<Files>() {
        files.items = std::mem::take(&mut cx.global_mut::<Files>().items);
        files.transfers = std::mem::take(&mut cx.global_mut::<Files>().transfers);
    }
    cx.set_global(files);
    if !state.read(cx).config.desktop.show_files {
        sync_positions(&state, &[], cx);
    } else if let Err(err) = launch(cx, state.clone()) {
        cx.global_mut::<Files>().items.clear();
        log::error!("Desktop Files: {err:#}");
    }
    cx.refresh_windows();
}

fn launch(cx: &mut App, state: Entity<ShellState>) -> anyhow::Result<()> {
    let program = std::env::current_exe()?
        .with_file_name(format!("paw-desktopfiles{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(program);
    let desktop = &state.read(cx).config.desktop;
    if desktop.show_hidden_files {
        cmd.arg("--show-hidden");
    }
    for name in &desktop.visible_dotfiles {
        cmd.arg(format!("--visible-dot={name}"));
    }
    paw_core::launch::widget_env(
        cmd.args(&desktop.hidden_categories)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
    );
    let mut child = platform::start_kept(&mut cmd)?;
    let output = child.stdout.take().unwrap();
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || {
        // Stable XIDs identify unchanged files. Decode only new thumbnails.
        let mut cache = HashMap::<u32, Entry>::new();
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(ids) = line
                .split_whitespace()
                .map(str::parse::<u32>)
                .collect::<std::result::Result<Vec<_>, _>>()
            else {
                continue;
            };
            let fresh: Vec<u32> = ids
                .iter()
                .copied()
                .filter(|id| !cache.contains_key(id))
                .collect();
            match read_items(&fresh) {
                Ok(items) if items.len() == fresh.len() => {
                    cache.extend(fresh.into_iter().zip(items));
                    let items: Vec<Entry> =
                        ids.iter().filter_map(|id| cache.get(id).cloned()).collect();
                    let live: std::collections::HashSet<_> = ids.into_iter().collect();
                    cache.retain(|id, _| live.contains(id));
                    if tx.send_blocking(items).is_err() {
                        break;
                    }
                }
                Ok(_) => continue,
                Err(err) => log::warn!("Desktop Files: {err:#}"),
            }
        }
    });
    let reader = cx.spawn(async move |cx| {
        while let Ok(items) = rx.recv().await {
            cx.update(|cx| {
                sync_positions(&state, &items, cx);
                cx.global_mut::<Files>().items = items;
                cx.refresh_windows();
            });
        }
        cx.update(|cx| {
            log::warn!("paw-desktopfiles stopped");
            let files = cx.global_mut::<Files>();
            files.items.clear();
            if let Some(mut child) = files.child.take() {
                let _ = child.wait();
            }
            cx.refresh_windows();
        });
    });
    let files = cx.global_mut::<Files>();
    files.child = Some(child);
    files.reader = Some(reader);
    Ok(())
}

pub fn change(state: &Entity<ShellState>, category: Option<&str>, cx: &mut App) {
    state.update(cx, |s, cx| {
        let desktop = &mut s.config.desktop;
        if category == Some("show-hidden") {
            desktop.show_hidden_files = !desktop.show_hidden_files;
        } else if let Some(key) = category {
            let hidden = &mut desktop.hidden_categories;
            if hidden.iter().any(|k| k == key) {
                hidden.retain(|k| k != key)
            } else {
                hidden.push(key.into())
            }
        } else {
            desktop.show_files = !running(cx);
            if !desktop.show_files {
                desktop.file_positions.clear();
            }
        }
        if let Err(err) = s.config.save() {
            log::error!("Desktop Files: {err:#}")
        }
        cx.notify();
    });
    start(state.clone(), cx);
}

struct Settings(Entity<ShellState>, Springs<&'static str>);
pub fn settings(state: Entity<ShellState>, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(338.), px(414.)), cx);
    let task = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            is_resizable: false,
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Desktop Files");
            window.activate_window();
            cx.new(|_| Settings(state, Springs::new(-1.)))
        },
    );
    cx.spawn(async move |_| {
        if let Err(err) = task.await {
            log::error!("Desktop Files: {err:#}")
        }
    })
    .detach();
}
impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::menu::colors(theme::appearance(window));
        let hidden = self.0.read(cx).config.desktop.hidden_categories.clone();
        let mut panel = div()
            .size_full()
            .bg(p.background)
            .font_family(theme::ui_font())
            .text_color(p.text)
            .p_5()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Show on the desktop"),
            );
        for (key, title) in [
            ("files", "Files"),
            ("folders", "Folders"),
            ("local", "Hard disks"),
            ("external", "External disks"),
            ("optical", "CDs and DVDs"),
            ("network", "Network volumes"),
            ("show-hidden", "Show Hidden Files"),
        ] {
            let on = if key == "show-hidden" {
                self.0.read(cx).config.desktop.show_hidden_files
            } else {
                !hidden.iter().any(|k| k == key)
            };
            let target = if on { 1. } else { 0. };
            if self.1.get(&key) < 0. {
                self.1.set(key, target)
            }
            self.1.go(key, target, Feel::new(0.32, 1.));
            let amount = self.1.get(&key);
            panel = panel.child(
                div()
                    .id(key)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(38.))
                    .rounded_md()
                    .px_2()
                    .hover(move |d| d.bg(p.separator))
                    .child(title)
                    .child(
                        div()
                            .rounded_full()
                            .w(px(32.))
                            .h(px(20.))
                            .p(px(2.))
                            .flex()
                            .bg(p.dim.blend(p.accent.opacity(amount)))
                            .child(
                                div()
                                    .ml(px(12. * amount))
                                    .size(px(16.))
                                    .rounded_full()
                                    .bg(rgb(0xffffff)),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        change(&this.0, Some(key), cx);
                        cx.notify()
                    })),
            );
        }
        if self.1.step(Instant::now()) {
            window.request_animation_frame()
        }
        panel
    }
}

const OPEN: u64 = 1;
const REVEAL: u64 = 2;
const COPY_NAME: u64 = 3;
const COPY_PATH: u64 = 4;
const RESET_POSITION: u64 = 5;
const SETTINGS: u64 = 6;
const TRASH: u64 = 7;
const RENAME: u64 = 8;
const MOVE: u64 = 9;
const HIDE: u64 = 10;
const UNHIDE: u64 = 11;
const PIN_FOLDER: u64 = 12;
const UNPIN_FOLDER: u64 = 13;

pub fn add_folder(state: Entity<ShellState>, cx: &mut App) {
    names::show(None, state, cx);
}

struct Transfer {
    target: Rect,
    finished: bool,
}

fn move_item(source: PathBuf, destination: PathBuf, target: Option<Rect>, cx: &mut App) {
    if on_desktop(&source)
        && !destination.starts_with(&source)
        && source.parent() != Some(&destination)
    {
        let Some(target) = target else {
            platform::move_files_into(vec![source], destination);
            return;
        };
        animate_transfer(
            source,
            target,
            move |path| platform::move_files_now(vec![path], destination),
            cx,
        );
    }
}

fn animate_transfer(
    source: PathBuf,
    target: Rect,
    operation: impl FnOnce(PathBuf) + Send + 'static,
    cx: &mut App,
) {
    let files = cx.global_mut::<Files>();
    if files.transfers.contains_key(&source) {
        return;
    }
    files.transfers.insert(
        source.clone(),
        Transfer {
            target,
            finished: false,
        },
    );
    files.selected = None;
    files.hovered = None;
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        // Run the operation and the closing animation concurrently. Keep
        // the icon tucked away until the companion confirms its removal.
        let delay = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(320));
        let (source, gone) = cx
            .background_spawn(async move {
                operation(source.clone());
                let gone = source
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                (source, gone)
            })
            .await;
        delay.await;
        cx.update(|cx| {
            let files = cx.global_mut::<Files>();
            if gone && files.items.iter().any(|e| e.path == source) {
                if let Some(t) = files.transfers.get_mut(&source) {
                    t.finished = true;
                }
            } else {
                // Cancelled, failed, copied across drives, or already gone.
                files.transfers.remove(&source);
            }
            names::refresh(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn icon_menu(volume: bool, manual: bool, editable: bool, hidden: bool) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::command("Open", OPEN)];
    if !volume {
        let reveal = if cfg!(windows) {
            "Show in Explorer"
        } else {
            "Show in File Manager"
        };
        items.push(MenuItem::command(reveal, REVEAL));
    }
    items.push(MenuItem::separator());
    if !volume {
        if editable {
            items.push(MenuItem::command("Rename…", RENAME));
            items.push(MenuItem::command("Move to Folder…", MOVE));
        }
        items.push(MenuItem::command("Copy Name", COPY_NAME));
    }
    items.push(MenuItem::command("Copy Path", COPY_PATH));
    items.push(MenuItem::separator());
    if manual {
        items.push(MenuItem::command("Reset Icon Position", RESET_POSITION));
    }
    items.push(MenuItem::command("Desktop Files Settings…", SETTINGS));
    if !volume && editable {
        items.push(MenuItem::separator());
        items.push(if hidden {
            MenuItem::command("Unhide", UNHIDE)
        } else {
            MenuItem::command("Hide", HIDE).hold()
        });
        items.push(MenuItem::command("Move to Trash", TRASH));
    }
    items
}

// Only offer file operations for direct children of the desktop. Mount
// points and drive roots must never be treated as ordinary folders.
fn on_desktop(path: &std::path::Path) -> bool {
    let desktop = dirs::desktop_dir().or_else(|| dirs::home_dir().map(|h| h.join("Desktop")));
    desktop.is_some_and(|dir| path.parent() == Some(dir.as_path()) && path.file_name().is_some())
}

fn open_item(path: &std::path::Path, cx: &mut App) {
    cx.global_mut::<Files>().opening = Some((path.to_owned(), Instant::now()));
    cx.refresh_windows();
    let result = platform::open_path_result(path);
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    cx.spawn(async move |cx| {
        if let Err(err) = result
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Launcher unavailable")))
        {
            cx.update(|cx| {
                crate::notify::show(
                    paw_core::Notification {
                        buttons: Vec::new(),
                        app: "Desktop Files".into(),
                        title: format!("Could not open {name}"),
                        body: err.to_string(),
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

fn show_icon_menu(
    path: PathBuf,
    volume: bool,
    at: Point<Pixels>,
    state: Entity<ShellState>,
    cx: &mut App,
) {
    menu::close_all(cx);
    cx.global_mut::<Files>().selected = Some(path.clone());
    cx.refresh_windows();
    let manual = state
        .read(cx)
        .config
        .desktop
        .file_positions
        .contains_key(path.to_string_lossy().as_ref());
    let hidden = cx
        .global::<Files>()
        .items
        .iter()
        .any(|item| item.path == path && item.hidden);
    let mut items = icon_menu(volume, manual, !volume && on_desktop(&path), hidden);
    if !volume
        && cx
            .global::<Files>()
            .items
            .iter()
            .any(|e| e.path == path && e.is_folder)
    {
        items.insert(
            1,
            if state.read(cx).config.dock.folders.contains(&path) {
                MenuItem::command("Remove from Dock", UNPIN_FOLDER)
            } else {
                MenuItem::command("Pin to Dock", PIN_FOLDER)
            },
        );
    }
    menu::open(
        items,
        Placement::Below(at),
        move |command, cx| match command {
            OPEN => open_item(&path, cx),
            PIN_FOLDER if path.is_dir() => state.update(cx, |s, cx| s.add_folder(path.clone(), cx)),
            UNPIN_FOLDER => state.update(cx, |s, cx| s.remove_folder(&path, cx)),
            REVEAL => cx.reveal_path(&path),
            COPY_NAME => {
                if let Some(name) = path.file_name() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        name.to_string_lossy().into_owned(),
                    ));
                }
            }
            COPY_PATH => cx.write_to_clipboard(ClipboardItem::new_string(
                path.to_string_lossy().into_owned(),
            )),
            RESET_POSITION => state.update(cx, |shell, cx| {
                shell
                    .config
                    .desktop
                    .file_positions
                    .remove(path.to_string_lossy().as_ref());
                if let Err(err) = shell.config.save() {
                    log::warn!("Desktop Files: {err:#}")
                }
                cx.notify();
                cx.refresh_windows();
            }),
            SETTINGS => settings(state, cx),
            TRASH | RENAME | HIDE | UNHIDE | MOVE
                if !volume
                    && on_desktop(&path)
                    && cx
                        .global::<Files>()
                        .items
                        .iter()
                        .any(|entry| entry.path == path && !entry.is_volume) =>
            {
                match command {
                    RENAME => names::show(Some(path), state, cx),
                    MOVE => {
                        platform::pick_folder_with_title("Move to Folder", cx, move |dest, cx| {
                            move_item(path, dest, None, cx)
                        })
                    }
                    HIDE | UNHIDE => names::set_hidden(&path, command == HIDE, state, cx),
                    _ => {
                        platform::trash_files(vec![path]);
                        deselect(cx);
                    }
                }
            }
            _ => {}
        },
        |_| {},
        cx,
    );
}

fn slots(area: Rect, occupied: &[Rect], count: usize) -> Vec<Rect> {
    let mut result = Vec::new();
    let mut spare = Vec::new();
    let mut x = area.x + area.w - 126.;
    while x >= area.x + 4. {
        let mut y = area.y + 10.;
        while y + 100. <= area.y + area.h - 96. {
            let blocked = occupied.iter().any(|r| {
                x < r.x + r.w + 6. && x + 122. > r.x && y < r.y + r.h + 6. && y + 106. > r.y
            });
            let cell = Rect {
                x,
                y,
                w: 116.,
                h: 100.,
            };
            if result.len() < count {
                result.push((cell, blocked));
            } else if !blocked {
                spare.push(cell);
            }
            y += 120.;
        }
        x -= 130.;
    }
    // Reserve each unaffected item's original cell. Only displaced icons
    // travel, to the nearest free cell, then return when the widget leaves.
    result
        .into_iter()
        .filter_map(|(cell, blocked)| {
            if !blocked {
                return Some(cell);
            }
            let nearest = spare
                .iter()
                .enumerate()
                .min_by_key(|(_, r)| ((cell.x - r.x).powi(2) + (cell.y - r.y).powi(2)) as u32)?
                .0;
            Some(spare.swap_remove(nearest))
        })
        .collect()
}

fn cell_key(area: Rect, cell: Rect) -> [u32; 2] {
    [
        ((area.x + area.w - 126. - cell.x) / 130.).round() as u32,
        ((cell.y - area.y - 10.) / 120.).round() as u32,
    ]
}

// Keep the automatic layout as the starting order. A manually placed
// item swaps with the occupant, or leaves its old cell free.
fn arrange(area: Rect, occupied: &[Rect], preferences: &[Option<[u32; 2]>]) -> Vec<Rect> {
    let mut cells = slots(area, occupied, preferences.len());
    let mut indices: HashMap<_, _> = cells
        .iter()
        .enumerate()
        .map(|(i, &r)| (cell_key(area, r), i))
        .collect();
    for r in slots(area, occupied, usize::MAX) {
        indices.entry(cell_key(area, r)).or_insert_with(|| {
            cells.push(r);
            cells.len() - 1
        });
    }
    for (i, key) in preferences.iter().take(cells.len()).enumerate() {
        let Some(key) = key else { continue };
        if let Some(&j) = indices.get(key) {
            let previous = cell_key(area, cells[i]);
            cells.swap(i, j);
            indices.insert(previous, j);
            indices.insert(*key, i);
        }
    }
    cells
}

// Compare with the layout that Reset Icon Position would produce.
fn automatic_cell(
    area: Rect,
    occupied: &[Rect],
    prefs: &[Option<[u32; 2]>],
    index: usize,
) -> Option<[u32; 2]> {
    let mut automatic = prefs.to_vec();
    *automatic.get_mut(index)? = None;
    arrange(area, occupied, &automatic)
        .get(index)
        .map(|&cell| cell_key(area, cell))
}

#[derive(Clone)]
struct DragIcon(PathBuf);

// Keep drawing in the grid so that release and cancellation continue
// from the pointer position with the same springs as widget avoidance.
struct DragMarker;
impl Render for DragMarker {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

struct Grab {
    x11: Option<paw_x11::file_drag::FileDrag>,
    path: PathBuf,
    offset: Point<Pixels>,
    pointer: Point<Pixels>,
}

fn folder_at<'a>(
    items: &'a [Entry],
    cells: &[Rect],
    source: &std::path::Path,
    pointer: Point<Pixels>,
) -> Option<&'a PathBuf> {
    let (x, y) = (f32::from(pointer.x), f32::from(pointer.y));
    items
        .iter()
        .zip(cells)
        .find(|(e, r)| {
            e.is_folder
                && e.path != source
                && x >= r.x + 20.
                && x <= r.x + r.w - 20.
                && y >= r.y
                && y <= r.y + 72.
        })
        .map(|(e, _)| &e.path)
}

fn nearest(cells: &[Rect], origin: Point<Pixels>) -> Option<Rect> {
    cells.iter().copied().min_by_key(|r| {
        ((r.x - f32::from(origin.x)).powi(2) + (r.y - f32::from(origin.y)).powi(2)) as u32
    })
}

#[derive(Default)]
pub struct Grid {
    marker: Option<Springs<u8>>,
    tiles: HashMap<PathBuf, Tile>,
}
struct Tile {
    entry: Entry,
    motion: Springs<u8>,
}
fn transfer_motion(motion: &mut Springs<u8>, transfer: Option<&Transfer>) {
    let close = Feel::new(0.37, 1.);
    motion.go(4, if transfer.is_some() { 1. } else { 0. }, close);
    if let Some(t) = transfer {
        motion.go(0, t.target.x, close);
        motion.go(1, t.target.y, close);
        motion.go(2, 0., close);
    }
}

fn external_drag_move(event: &DragMoveEvent<ExternalPaths>, window: &mut Window, cx: &mut App) {
    cx.global_mut::<Files>().external = Some(event.event.position);
    // Input callbacks have no current GPUI view. Refresh the window here
    // and let the marker request animation frames from render.
    window.refresh();
}

// Paint the same drag image in both native surfaces. Keep mouse capture
// on the desktop so a dock preview cannot intercept its own drop.
pub(crate) struct DragPreview {
    entry: Entry,
    screen: Point<Pixels>,
    alpha: f32,
    highlight: f32,
    closing: f32,
}
impl DragPreview {
    pub(crate) fn render(&self, origin: Point<Pixels>) -> Div {
        tile_content(
            &self.entry,
            self.screen - origin,
            self.alpha,
            self.highlight,
            self.closing,
        )
    }
}
fn tile_content(e: &Entry, at: Point<Pixels>, alpha: f32, highlight: f32, closing: f32) -> Div {
    let scale = 1. - 0.87 * closing;
    let item = div()
        .absolute()
        .left(at.x)
        .top(at.y)
        .w(px(116.))
        .h(px(100.))
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .opacity(alpha)
        .font_family(theme::ui_font())
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xffffff));
    let mut picture = div()
        .rounded_lg()
        .bg(hsla(0., 0., 1., 0.22 * highlight * (1. - closing)))
        .size(px(66.))
        .flex()
        .items_center()
        .justify_center();
    if let Some(image) = &e.image {
        let w = (62. - 5. * highlight) * scale * e.ratio.min(1.);
        let h = (62. - 5. * highlight) * scale / e.ratio.max(1.);
        picture = picture.child(
            div()
                .when(e.photo, |d| d.p(px(2.)).bg(rgb(0xffffff)).shadow_md())
                .child(img(image.clone()).w(px(w)).h(px(h))),
        );
    } else {
        picture = picture.child(
            svg()
                .path(paw_ui::status_icon("desktopfiles"))
                .size(px(50. * scale)),
        );
    }
    item.child(picture).child(
        div()
            .opacity((1. - closing).powi(2))
            .max_w(px(116.))
            .truncate()
            .px_1()
            .rounded_sm()
            .bg(hsla(0., 0., 0., 0.26).blend(theme::accent().opacity(highlight)))
            .child(e.label.clone()),
    )
}
impl Grid {
    pub fn layer(
        &mut self,
        area: Rect,
        occupied: &[Rect],
        state: &Entity<ShellState>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement + use<> {
        let mut layer = div()
            .id("desktop-file-grid")
            .absolute()
            .top_0()
            .left_0()
            .size_full();
        if !cx.has_active_drag() && cx.global::<Files>().grab.is_some() {
            crate::dock::file_hover(None, false, cx);
            cx.global_mut::<Files>().grab = None;
        }
        if let Some(g) = &mut cx.global_mut::<Files>().grab
            && let Some(x) = &mut g.x11
            && !matches!(x.poll(), Ok(false))
        {
            g.x11 = None;
        }
        if !cx.has_active_drag() {
            cx.global_mut::<Files>().external = None;
        }
        let files = cx.global::<Files>();
        let positions = &state.read(cx).config.desktop.file_positions;
        let prefs: Vec<_> = files
            .items
            .iter()
            .map(|e| positions.get(e.path.to_string_lossy().as_ref()).copied())
            .collect();
        let mut prefs = prefs;
        if !files.arrivals.is_empty() {
            let mut placed = Vec::new();
            for (i, e) in files.items.iter().enumerate() {
                if let Some(&(key, time)) = files.arrivals.get(&e.path)
                    && time.elapsed().as_secs() < 10
                {
                    let manual = automatic_cell(area, occupied, &prefs, i) != Some(key);
                    if manual {
                        prefs[i] = Some(key);
                    }
                    placed.push((e.path.clone(), key, manual));
                }
            }
            let state = state.clone();
            cx.defer(move |cx| {
                let files = cx.global_mut::<Files>();
                files
                    .arrivals
                    .retain(|_, (_, time)| time.elapsed().as_secs() < 10);
                let mut updates = Vec::new();
                for (path, key, manual) in placed {
                    if files.arrivals.remove(&path).is_some()
                        && manual
                        && files.items.iter().any(|e| e.path == path)
                    {
                        updates.push((path, key));
                    }
                }
                if !updates.is_empty() {
                    state.update(cx, |s, cx| {
                        for (path, key) in updates {
                            s.config.desktop.file_positions.retain(|_, v| *v != key);
                            s.config
                                .desktop
                                .file_positions
                                .insert(path.to_string_lossy().into_owned(), key);
                        }
                        if let Err(e) = s.config.save() {
                            log::warn!("Desktop Files: {e:#}")
                        }
                        cx.notify();
                    });
                }
            });
        }
        let files = cx.global::<Files>();
        let cells = arrange(area, occupied, &prefs);
        let drag = files.grab.as_ref();
        let movable =
            drag.is_some_and(|g| files.items.iter().any(|e| e.path == g.path && !e.is_volume));
        let folder = drag
            .filter(|_| movable)
            .and_then(|g| folder_at(&files.items, &cells, &g.path, g.pointer));
        let free: Vec<_> = cells
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                files
                    .items
                    .get(*i)
                    .is_none_or(|e| drag.is_some_and(|g| g.path == e.path))
            })
            .map(|(_, r)| *r)
            .collect();
        let now = Instant::now();
        let marker_feel = Feel::new(0.24, 1.);
        if drag.is_some() {
            window.request_animation_frame();
        }
        let external = files
            .external
            .filter(|p| folder_at(&files.items, &cells, std::path::Path::new(""), *p).is_none());
        let mark = drag
            .filter(|g| {
                g.x11.as_ref().is_none_or(|x| !x.outside())
                    && crate::dock::file_target(window.bounds().origin + g.pointer, cx).is_none()
            })
            .map(|g| g.pointer - g.offset)
            .or_else(|| external.map(|p| p - point(px(58.), px(33.))));
        if let Some(at) = mark
            && folder.is_none()
            && let Some(cell) = nearest(&free, at)
        {
            let marker = self.marker.get_or_insert_with(|| {
                let mut m = Springs::new(0.);
                m.set(0, cell.x);
                m.set(1, cell.y);
                m
            });
            marker.go(0, cell.x, marker_feel);
            marker.go(1, cell.y, marker_feel);
            marker.go(2, 1., marker_feel);
        } else if let Some(marker) = &mut self.marker {
            marker.go(2, 0., marker_feel);
        }
        if let Some(marker) = &mut self.marker {
            if marker.step(now) {
                window.request_animation_frame()
            }
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(marker.get(&0)))
                    .top(px(marker.get(&1)))
                    .w(px(116.))
                    .h(px(100.))
                    .opacity(marker.get(&2))
                    .rounded_lg()
                    .border_1()
                    .border_color(hsla(0., 0., 1., 0.46))
                    .bg(hsla(0., 0., 1., 0.12)),
            );
            if drag.is_none() && marker.get(&2) == 0. {
                self.marker = None
            }
        }
        let feel = Feel::new(0.43, 1.);
        for tile in self.tiles.values_mut() {
            tile.motion.go(2, 0., feel)
        }
        for (entry, r) in cx.global::<Files>().items.iter().zip(&cells) {
            let tile = self.tiles.entry(entry.path.clone()).or_insert_with(|| {
                let mut motion = Springs::new(0.);
                motion.set(0, r.x);
                motion.set(1, r.y + 8.);
                Tile {
                    entry: entry.clone(),
                    motion,
                }
            });
            tile.entry = entry.clone();
            if let Some(g) = drag.filter(|g| g.path == entry.path) {
                let at = g.pointer - g.offset;
                tile.motion.set(0, f32::from(at.x));
                tile.motion.set(1, f32::from(at.y));
            } else {
                tile.motion.go(0, r.x, feel);
                tile.motion.go(1, r.y, feel);
            }
            tile.motion.go(2, if entry.hidden { 0.5 } else { 1. }, feel);
            let files = cx.global::<Files>();
            let selected =
                files.selected.as_ref() == Some(&entry.path) || folder == Some(&entry.path);
            let hover = files.hovered.as_ref() == Some(&entry.path);
            tile.motion.go(
                3,
                if selected {
                    1.
                } else if hover {
                    0.36
                } else {
                    0.
                },
                Feel::new(0.28, 1.),
            );
        }
        // Also animate a tile when a fast filesystem move has already
        // removed its entry from the current snapshot.
        for (path, tile) in &mut self.tiles {
            let transfer = files.transfers.get(path);
            let over = folder.is_some() && drag.is_some_and(|g| &g.path == path);
            tile.motion.go(
                5,
                if over || transfer.is_some() { 1. } else { 0. },
                Feel::new(0.24, 1.),
            );
            transfer_motion(&mut tile.motion, transfer);
        }
        self.tiles.retain(|path, t| {
            let moving = t.motion.step(now);
            if moving {
                window.request_animation_frame()
            }
            moving || t.motion.get(&2) > 0. || files.transfers.contains_key(path)
        });
        let mut previews = Vec::new();
        let mut ordered: Vec<_> = self.tiles.iter().collect();
        ordered.sort_by_key(|(path, _)| {
            files.transfers.contains_key(*path) || drag.is_some_and(|g| &g.path == *path)
        });
        let mut launch_image = None;
        for (path, tile) in ordered {
            let e = &tile.entry;
            if let Some((_, started)) = files.opening.as_ref().filter(|(p, _)| p == path) {
                let t = now.saturating_duration_since(*started).as_secs_f32() / 0.42;
                if t < 1. {
                    window.request_animation_frame();
                    let side = 62. + 66. * (1. - (1. - t).powi(3));
                    let mut echo = div()
                        .absolute()
                        .left(px(tile.motion.get(&0) + 58. - side / 2.))
                        .top(px(tile.motion.get(&1) + 33. - side / 2.))
                        .size(px(side))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity((1. - t).powi(2) * tile.motion.get(&2));
                    if let Some(icon) = &e.image {
                        echo = echo.child(
                            img(icon.clone())
                                .w(px(side * e.ratio.min(1.)))
                                .h(px(side / e.ratio.max(1.))),
                        );
                    } else {
                        echo = echo.child(
                            svg()
                                .path(paw_ui::status_icon("desktopfiles"))
                                .size(px(side))
                                .text_color(rgb(0xffffff)),
                        );
                    }
                    launch_image = Some(echo);
                }
            }
            let closing = tile.motion.get(&4);

            let alpha = tile.motion.get(&2) * (1. - 0.42 * tile.motion.get(&5));
            let highlight = tile.motion.get(&3);

            let at = point(px(tile.motion.get(&0)), px(tile.motion.get(&1)));
            if alpha > 0.001
                && (drag.is_some_and(|g| &g.path == path) || files.transfers.contains_key(path))
            {
                previews.push(DragPreview {
                    entry: e.clone(),
                    screen: window.bounds().origin + at,
                    alpha,
                    highlight,
                    closing,
                });
            }
            let mut item = tile_content(e, at, alpha, highlight, closing)
                .id(SharedString::from(format!("desktop:{}", path.display())));
            if files.transfers.contains_key(path) {
                if alpha > 0.001 {
                    layer = layer.child(item);
                }
                continue;
            }
            let target = path.clone();
            let hovered = target.clone();
            let menu_path = target.clone();
            let volume = e.is_volume;
            let menu_state = state.clone();
            item = item
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    cx.stop_propagation();
                    show_icon_menu(
                        menu_path.clone(),
                        volume,
                        window.bounds().origin + event.position,
                        menu_state.clone(),
                        cx,
                    );
                })
                .on_drag(DragIcon(path.clone()), move |icon, offset, window, cx| {
                    let x11 = if !volume
                        && let platform::NativeHandle::X11(id) = platform::native_handle(window)
                    {
                        let dock = match crate::dock::handle() {
                            platform::NativeHandle::X11(id) => id,
                            _ => 0,
                        };
                        paw_x11::file_drag::FileDrag::new(id, dock, &icon.0)
                            .map_err(|e| log::warn!("XDND: {e:#}"))
                            .ok()
                    } else {
                        None
                    };
                    let files = cx.global_mut::<Files>();
                    files.selected = Some(icon.0.clone());
                    files.grab = Some(Grab {
                        x11,
                        path: icon.0.clone(),
                        offset,
                        pointer: window.mouse_position(),
                    });
                    cx.refresh_windows();
                    cx.new(|_| DragMarker)
                })
                .on_hover(move |over, _, cx| {
                    let files = cx.global_mut::<Files>();
                    if *over {
                        files.hovered = Some(hovered.clone())
                    } else if files.hovered.as_ref() == Some(&hovered) {
                        files.hovered = None
                    }
                    cx.refresh_windows();
                })
                .on_click(move |event, _, cx| {
                    cx.global_mut::<Files>().selected = Some(target.clone());
                    cx.refresh_windows();
                    cx.stop_propagation();
                    if event.click_count() == 2 && !event.is_right_click() {
                        open_item(&target, cx)
                    }
                });
            if e.is_folder {
                let folder = e.path.clone();
                item = item
                    .drag_over::<ExternalPaths>(|style, _, _, _| {
                        style.rounded_lg().bg(theme::accent().opacity(0.38))
                    })
                    .on_drop(move |paths: &ExternalPaths, _, cx| {
                        cx.stop_propagation();
                        receive(paths, Some(folder.clone()), cx);
                    });
            }
            layer = layer.child(item);
        }
        crate::dock::drag_previews(previews, cx);
        layer = layer.children(launch_image);
        let state = state.clone();
        let occupied = occupied.to_vec();

        let external_cells = free.clone();
        layer
            .on_drag_move::<ExternalPaths>(external_drag_move)
            .on_drop(move |paths: &ExternalPaths, window, cx| {
                cx.global_mut::<Files>().external = None;
                let origin = window.mouse_position() - point(px(58.), px(33.));
                let mut sorted = external_cells.clone();
                sorted.sort_by_key(|r| {
                    ((r.x - f32::from(origin.x)).powi(2) + (r.y - f32::from(origin.y)).powi(2))
                        as u32
                });
                drops::receive_at(
                    paths,
                    None,
                    sorted
                        .iter()
                        .take(paths.paths().len())
                        .map(|&r| cell_key(area, r))
                        .collect(),
                    cx,
                );
            })
            .on_drag_move::<DragIcon>(move |event, window, cx| {
                let files = cx.global::<Files>();
                let source = files.grab.as_ref().and_then(|g| {
                    files
                        .items
                        .iter()
                        .find(|e| e.path == g.path && !e.is_volume)
                });
                if let Some(e) = source {
                    crate::dock::file_hover(
                        Some(window.bounds().origin + event.event.position),
                        e.is_folder,
                        cx,
                    );
                }
                #[cfg(windows)]
                let dock = match crate::dock::handle() {
                    platform::NativeHandle::Win32(hwnd) => hwnd,
                    _ => 0,
                };
                #[cfg(windows)]
                if let platform::NativeHandle::Win32(hwnd) = platform::native_handle(window)
                    && paw_win32::system::pointer_left_desktop(hwnd, dock)
                    && let Some(path) = cx.global::<Files>().grab.as_ref().and_then(|g| {
                        cx.global::<Files>()
                            .items
                            .iter()
                            .find(|e| e.path == g.path && !e.is_volume)
                            .map(|e| e.path.clone())
                    })
                {
                    crate::dock::file_hover(None, false, cx);
                    cx.global_mut::<Files>().grab = None;
                    cx.stop_active_drag(window);
                    cx.spawn(async move |cx| {
                        platform::drag_file(&path);
                        cx.update(names::refresh);
                    })
                    .detach();
                    return;
                }
                #[cfg(not(windows))]
                let _ = window;
                if let Some(g) = &mut cx.global_mut::<Files>().grab {
                    g.pointer = event.event.position;
                    if let Some(x) = &mut g.x11
                        && let Err(e) = x.update(event.event.modifiers.control)
                    {
                        log::warn!("XDND: {e:#}");
                    }
                }
            })
            .on_drop(move |icon: &DragIcon, window, cx| {
                crate::dock::file_hover(None, false, cx);
                let Some(grab) = cx
                    .global_mut::<Files>()
                    .grab
                    .take()
                    .filter(|g| g.path == icon.0)
                else {
                    return;
                };
                if let Some(x) = grab.x11
                    && x.outside()
                {
                    cx.background_spawn(async move {
                        if let Err(err) = x.finish() {
                            log::warn!("XDND: {err:#}")
                        }
                    })
                    .detach();
                    return;
                }
                let Some(index) = cx
                    .global::<Files>()
                    .items
                    .iter()
                    .position(|entry| entry.path == icon.0)
                else {
                    return;
                };
                let items = &cx.global::<Files>().items;
                let origin = window.bounds().origin;
                if let Some((action, center)) =
                    crate::dock::file_target(origin + window.mouse_position(), cx)
                {
                    use crate::dock::FileDrop;
                    if items[index].is_volume || !on_desktop(&icon.0) {
                        return;
                    }
                    let at = center - origin;
                    let target = Rect {
                        x: f32::from(at.x) - 58.,
                        y: f32::from(at.y) - 33.,
                        w: 116.,
                        h: 100.,
                    };
                    match action {
                        FileDrop::Trash => animate_transfer(
                            icon.0.clone(),
                            target,
                            |path| platform::trash_files_now(vec![path]),
                            cx,
                        ),
                        FileDrop::Into(dest) => move_item(icon.0.clone(), dest, Some(target), cx),
                        FileDrop::OpenWith(app) => state
                            .read(cx)
                            .open_files_with(&app, std::slice::from_ref(&icon.0)),
                        FileDrop::Pin if items[index].is_folder => {
                            state.update(cx, |s, cx| s.add_folder(icon.0.clone(), cx))
                        }
                        FileDrop::Pin => {}
                    }
                    return;
                }
                if !items[index].is_volume
                    && let Some(dest) = folder_at(items, &cells, &icon.0, window.mouse_position())
                {
                    let cell = items
                        .iter()
                        .zip(&cells)
                        .find(|(e, _)| e.path == *dest)
                        .map(|(_, r)| *r);
                    move_item(icon.0.clone(), dest.clone(), cell, cx);
                    cx.refresh_windows();
                    return;
                }
                let Some(cell) = nearest(&free, window.mouse_position() - grab.offset) else {
                    return;
                };
                let key = cell_key(area, cell);
                state.update(cx, |shell, cx| {
                    let positions = &mut shell.config.desktop.file_positions;
                    let path = icon.0.to_string_lossy();
                    if automatic_cell(area, &occupied, &prefs, index) == Some(key) {
                        if positions.remove(path.as_ref()).is_none() {
                            return;
                        }
                    } else {
                        if positions.get(path.as_ref()) == Some(&key) {
                            return;
                        }
                        positions.retain(|_, v| *v != key);
                        positions.insert(path.into_owned(), key);
                    }
                    if let Err(err) = shell.config.save() {
                        log::warn!("Desktop Files: {err:#}")
                    }
                    cx.notify();
                });
                cx.refresh_windows();
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Rect, arrange, cell_key, nearest, slots};
    use gpui::{point, px};

    #[test]
    #[cfg(windows)]
    #[ignore = "requires a Windows graphical session"]
    fn external_drag_enter_refreshes_outside_render() {
        use gpui::{
            AppContext, Context, ExternalPaths, FileDropEvent, PlatformInput, Window,
            WindowOptions, div, prelude::*,
        };
        struct Probe;
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .on_drag_move::<ExternalPaths>(super::external_drag_move)
            }
        }
        let passed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let result = passed.clone();
        gpui_platform::application().run(move |cx| {
            cx.set_global(super::Files::default());
            let task = cx.open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Probe),
            );
            cx.spawn(async move |cx| {
                let handle = task.await.unwrap();
                cx.update_window(handle.into(), |_, window, cx| {
                    let _ = window.draw(cx);
                    let first = point(px(10.), px(10.));
                    let second = point(px(30.), px(30.));
                    window.dispatch_event(
                        PlatformInput::FileDrop(FileDropEvent::Entered {
                            position: first,
                            paths: ExternalPaths(
                                vec![std::path::PathBuf::from("example.txt")].into(),
                            ),
                        }),
                        cx,
                    );
                    assert_eq!(cx.global::<super::Files>().external, Some(first));
                    window.dispatch_event(
                        PlatformInput::FileDrop(FileDropEvent::Pending { position: second }),
                        cx,
                    );
                    assert_eq!(cx.global::<super::Files>().external, Some(second));
                    window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Exited), cx);
                    result.store(true, std::sync::atomic::Ordering::SeqCst);
                    cx.quit();
                })
                .unwrap();
            })
            .detach();
        });
        assert!(passed.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn transfer_overrides_stale_grid_until_cancelled() {
        let mut m = super::Springs::new(0.);
        m.set(0, 200.);
        m.set(2, 1.);
        let transfer = super::Transfer {
            target: Rect {
                x: 240.,
                y: 100.,
                w: 116.,
                h: 100.,
            },
            finished: false,
        };
        let now = std::time::Instant::now();
        for frame in 0..90 {
            m.go(0, 20., super::Feel::new(0.43, 1.));
            m.go(2, 1., super::Feel::new(0.43, 1.));
            super::transfer_motion(&mut m, (frame < 45).then_some(&transfer));
            m.step(now + std::time::Duration::from_millis(frame * 16));
            if frame < 45 {
                assert!(m.get(&0) >= 200.);
            }
            if frame == 44 {
                assert!(m.get(&2) < 0.01 && m.get(&4) > 0.99);
            }
        }
        assert!(m.get(&0) < 21. && m.get(&2) > 0.99);
    }

    #[test]
    fn returning_to_automatic_cell_respects_widgets_and_other_icons() {
        let area = Rect {
            x: 0.,
            y: 28.,
            w: 800.,
            h: 580.,
        };
        let prefs = [Some([3, 1]), None];
        assert_eq!(super::automatic_cell(area, &[], &prefs, 0), Some([0, 0]));
        let widget = slots(area, &[], 2)[0];
        let expected = cell_key(area, slots(area, &[widget], 2)[0]);
        assert_ne!(expected, [0, 0]);
        assert_eq!(
            super::automatic_cell(area, &[widget], &prefs, 0),
            Some(expected)
        );
        let other = [Some([3, 1]), Some([0, 0])];
        assert_eq!(super::automatic_cell(area, &[], &other, 0), Some([0, 1]));
    }

    #[test]
    fn positions_follow_visible_snapshot() {
        use std::{collections::BTreeMap, path::Path};
        let mut positions = BTreeMap::from([
            ("visible".to_owned(), [3, 4]),
            ("hidden".to_owned(), [0, 0]),
            ("removed".to_owned(), [1, 2]),
            ("disconnected".to_owned(), [2, 3]),
        ]);
        let visible = [Path::new("visible"), Path::new("new")]
            .into_iter()
            .collect();
        assert!(super::retain_visible(&mut positions, &visible));
        assert_eq!(positions, BTreeMap::from([("visible".to_owned(), [3, 4])]));
        assert!(!super::retain_visible(&mut positions, &visible));
        assert!(super::retain_visible(&mut positions, &Default::default()));
        assert!(positions.is_empty());
    }

    #[test]
    fn only_a_folder_icon_accepts_a_move() {
        let entries = ["file", "folder"].map(|name| super::Entry {
            hidden: false,
            path: name.into(),
            label: name.into(),
            is_volume: false,
            is_folder: name == "folder",
            image: None,
            photo: false,
            ratio: 1.,
        });
        let cells = slots(
            Rect {
                x: 0.,
                y: 0.,
                w: 500.,
                h: 500.,
            },
            &[],
            2,
        );
        let at = |i: usize| point(px(cells[i].x + 58.), px(cells[i].y + 33.));
        assert_eq!(
            super::folder_at(&entries, &cells, &entries[0].path, at(1)),
            Some(&entries[1].path)
        );
        assert!(super::folder_at(&entries, &cells, &entries[1].path, at(1)).is_none());
        assert!(super::folder_at(&entries, &cells, &entries[1].path, at(0)).is_none());
    }

    #[test]
    fn hide_requires_the_same_hold_as_restart() {
        let menu = super::icon_menu(false, false, true, false);
        let hidden = super::icon_menu(false, false, true, true);
        assert!(
            hidden
                .iter()
                .any(|item| item.label == "Unhide" && !item.hold)
        );
        assert!(!hidden.iter().any(|item| item.label == "Hide"));
        assert!(menu.iter().any(|i| i.label == "Hide" && i.hold));
        assert!(menu.iter().any(|i| i.label == "Rename…"));
        for item in super::icon_menu(true, false, true, false) {
            assert!(!matches!(
                item.label.as_str(),
                "Rename…" | "Hide" | "Move to Folder…"
            ));
        }
    }

    #[test]
    fn icon_actions_depend_on_item_and_position() {
        let labels = |volume, manual, editable| {
            super::icon_menu(volume, manual, editable, false)
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        let drive = labels(true, true, true);
        assert!(drive.iter().any(|s| s == "Reset Icon Position"));
        assert!(!drive.iter().any(|s| s == "Move to Trash"));
        let file = labels(false, false, true);
        assert!(file.iter().any(|s| s == "Move to Trash"));
        assert!(!file.iter().any(|s| s == "Reset Icon Position"));
        assert!(
            !labels(false, true, false)
                .iter()
                .any(|s| s == "Move to Trash")
        );
    }

    #[test]
    fn drag_preserves_other_icons_and_restores_after_widget_moves() {
        let area = Rect {
            x: 0.,
            y: 28.,
            w: 800.,
            h: 580.,
        };
        let prefs = [Some([2, 1]), None, Some([0, 0])];
        let cells = arrange(area, &[], &prefs);
        assert_eq!(cell_key(area, cells[0]), [2, 1]);
        assert_eq!(cell_key(area, cells[1]), [0, 1]);
        assert_eq!(cell_key(area, cells[2]), [0, 0]);
        let blocked = arrange(area, &[cells[0]], &prefs);
        assert!(blocked.iter().all(|&r| cell_key(area, r) != [2, 1]));
        let mut keys: Vec<_> = blocked.iter().map(|&r| cell_key(area, r)).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), blocked.len());
        let wider = Rect { w: 1000., ..area };
        let restored = arrange(wider, &[], &prefs);
        assert_eq!(restored[0].x, cells[0].x + 200.);
        let near = point(px(cells[0].x + 10.), px(cells[0].y + 8.));
        assert_eq!(nearest(&cells, near).unwrap().x, cells[0].x);
        assert!(nearest(&[], near).is_none());
    }
    #[test]
    fn grid_reserves_widget_and_dock_space() {
        let area = Rect {
            x: 0.,
            y: 28.,
            w: 800.,
            h: 580.,
        };
        let free = slots(area, &[], usize::MAX);
        assert_eq!(free[0].x, 674.);
        assert_eq!(free[1].y, 158.);
        let taken = Rect {
            x: 700.,
            y: 40.,
            w: 88.,
            h: 180.,
        };
        let remaining = slots(area, &[taken], usize::MAX);
        assert_eq!(remaining[0].y, 278.);
        let moved = slots(area, &[taken], 4);
        assert_eq!(moved.len(), 4);
        assert_eq!(moved[2].y, free[2].y);
        assert_eq!(moved[3].y, free[3].y);
        assert!(moved[0].x < free[0].x);
        assert_eq!(remaining.len() + 2, free.len());
        assert!(remaining.iter().all(|r| r.y + r.h <= 512.));
        assert!(slots(area, &[area], usize::MAX).is_empty());
    }
}
