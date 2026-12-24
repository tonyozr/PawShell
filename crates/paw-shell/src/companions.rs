//! Tray apps kept in Control Center: remembered like widgets, started by
//! the shell when their icon is not up after sign-in (see
//! `paw_core::tray`). Those in the user's groups are remembered too (for
//! their tiles), but never started.

use std::collections::HashMap;
use std::process::Child;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use paw_core::tray::{self as model, TrayCompanionsFile};

use crate::state::{ShellState, TrayItem};

/// How often the shell looks whether Control Center tray apps run.
const WATCH: Duration = Duration::from_secs(2);
/// Ending sooner than this after starting counts as a failure.
const QUICK: Duration = Duration::from_secs(30);
/// After this many failures in a row it is no longer started on its own.
const GIVE_UP: u32 = 5;
/// Started, but no tray icon yet: after this it counts as a failure.
const COMING_UP: Duration = Duration::from_secs(20);

fn backoff(failures: u32) -> Duration {
    Duration::from_secs((1u64 << failures.min(9)).min(300))
}

/// How a kept companion's program does.
#[derive(Default)]
struct Run {
    child: Option<Child>,
    started: Option<Instant>,
    up: Option<Instant>,
    failures: u32,
    next: Option<Instant>,
}

/// How a kept companion is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Up,
    Starting,
    Waiting,
    Failed,
    Off,
}

pub struct Companions {
    state: Entity<ShellState>,
    file: TrayCompanionsFile,
    runs: HashMap<String, Run>,
    _watch: Task<()>,
}

struct CompanionsGlobal(Entity<Companions>);
impl Global for CompanionsGlobal {}

pub fn companions(cx: &App) -> Option<Entity<Companions>> {
    cx.try_global::<CompanionsGlobal>().map(|g| g.0.clone())
}

/// Starts supervising Control Center tray companions.
pub fn start(state: Entity<ShellState>, cx: &mut App) {
    let entity = cx.new(|cx| Companions::new(state, cx));
    cx.set_global(CompanionsGlobal(entity));
}

impl Companions {
    fn new(state: Entity<ShellState>, cx: &mut Context<Self>) -> Self {
        let (mut file, first_run) = TrayCompanionsFile::load();
        offer_built_in(&mut file, first_run, &state, cx);
        let repaired = repair_built_in(&mut file);
        let menubar = &state.read(cx).config.menubar;
        if file.settle(|key| menubar.starts_with_shell(key)) || repaired {
            // An empty command stays Off and is never learned: the icon
            // only reports its command while it is running.
            if let Err(err) = file.save() {
                log::warn!("tray companions: {err:#}");
            }
        }
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH).await;
                if this.update(cx, |this, cx| this.watch(cx)).is_err() {
                    break;
                }
            }
        });
        Companions {
            state,
            file,
            runs: HashMap::new(),
            _watch: watch,
        }
    }

    fn save(&self) {
        if let Err(err) = self.file.save() {
            log::error!("tray companions: {err:#}");
        }
    }

    /// Takes `[[tray]]` as it is in `config.toml` now (it may have been
    /// edited). One that cannot be read leaves what is known.
    fn reload(&mut self) {
        match paw_core::config::Config::load() {
            Ok(config) => self.file.trays = config.trays.unwrap_or_default(),
            Err(err) => log::error!("{err:#}; tray companions stay as they were"),
        }
    }

    fn is_up(&self, key: &str, cx: &App) -> bool {
        self.state
            .read(cx)
            .tray
            .iter()
            .any(|t| t.key.as_ref() == key)
    }

    /// Whether it is started with the shell; `None` when it is not known.
    pub fn autostarts(&self, key: &str) -> Option<bool> {
        self.file.get(key).map(|t| t.autostarts())
    }

    /// Has it started with the shell, or not. One that runs stays.
    pub fn set_autostart(&mut self, key: &str, on: bool, cx: &mut Context<Self>) {
        self.reload();
        let Some(companion) = self.file.get_mut(key) else {
            return;
        };
        companion.autostart = Some(on);
        self.save();
        // Turned on again: tried anew, also after it was given up.
        if self.runs.get(key).is_some_and(|r| r.child.is_none()) {
            self.runs.remove(key);
        }
        self.state.update(cx, |_, cx| cx.notify());
    }

    pub fn status(&self, key: &str, cx: &App) -> Status {
        if self.is_up(key, cx) {
            return Status::Up;
        }
        let Some(companion) = self.file.get(key) else {
            return Status::Off;
        };
        let run = self.runs.get(key);
        if run.is_some_and(|r| r.child.is_some()) {
            Status::Starting
        } else if run.is_some_and(|r| r.failures >= GIVE_UP) {
            Status::Failed
        } else if companion.autostarts() && !companion.command.is_empty() {
            Status::Waiting
        } else {
            Status::Off
        }
    }

    /// Companions whose icons should show in Control Center even when the
    /// process is not up yet (placeholder tiles). Not in a group: it shows
    /// what runs.
    pub fn placeholders(&self, cx: &App) -> Vec<(String, String, Status)> {
        let state = self.state.read(cx);
        self.file
            .trays
            .iter()
            .filter(|t| state.config.menubar.starts_with_shell(&t.key))
            .filter(|t| !state.tray.iter().any(|live| live.key.as_ref() == t.key))
            .map(|t| {
                let title = if t.title.is_empty() {
                    t.key.clone()
                } else {
                    t.title.clone()
                };
                (t.key.clone(), title, self.status(&t.key, cx))
            })
            .collect()
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let wanted: Vec<(String, Vec<String>)> = {
            let state = self.state.read(cx);
            self.file
                .trays
                .iter()
                .filter(|t| t.autostarts() && state.config.menubar.starts_with_shell(&t.key))
                .filter(|t| !t.command.is_empty())
                .map(|t| (t.key.clone(), t.command.clone()))
                .collect()
        };

        // Moved to a group meanwhile: no longer looked after.
        self.runs
            .retain(|key, _| wanted.iter().any(|(wanted, _)| wanted == key));

        let mut changed = false;
        for (key, command) in wanted {
            if self.is_up(&key, cx) {
                if let Some(run) = self.runs.get_mut(&key) {
                    if run.up.is_none() {
                        run.up = Some(now);
                        run.failures = 0;
                        run.child = None;
                        changed = true;
                    }
                }
                continue;
            }
            let run = self.runs.entry(key.clone()).or_default();
            if let Some(child) = &mut run.child {
                let ended = !matches!(child.try_wait(), Ok(None));
                let late = run.started.is_some_and(|t| now - t > COMING_UP);
                if !ended && !late {
                    continue;
                }
                if !ended {
                    log::warn!(
                        "tray companions: {} runs but shows no icon",
                        command.join(" ")
                    );
                    run.child = None;
                    run.failures = GIVE_UP;
                    changed = true;
                    continue;
                }
                run.child = None;
                if run.up.is_none_or(|up| now - up < QUICK) {
                    run.failures += 1;
                }
                run.next = Some(now + backoff(run.failures));
                changed = true;
                if run.failures >= GIVE_UP {
                    log::warn!(
                        "tray companions: {} keeps ending; not started again",
                        command.join(" ")
                    );
                }
            }
            if run.failures >= GIVE_UP || run.next.is_some_and(|t| now < t) {
                continue;
            }
            run.up = None;
            run.started = Some(now);
            match spawn(&command) {
                Ok(child) => {
                    log::info!("tray companions: started {}", command.join(" "));
                    run.child = Some(child);
                }
                Err(err) => {
                    log::warn!("tray companions: cannot start {}: {err}", command.join(" "));
                    run.failures += 1;
                    run.next = Some(now + backoff(run.failures));
                }
            }
            changed = true;
        }
        if changed {
            cx.notify();
            // Control Center observes the shell state for placeholder tiles.
            self.state.update(cx, |_, cx| cx.notify());
        }
    }

    fn remember(&mut self, item: &TrayItem, starts: bool) {
        let command = launch_of(item.key.as_ref(), item.command.clone());
        let title = if item.app.is_empty() {
            item.tooltip.lines().next().unwrap_or_default().to_string()
        } else {
            item.app.to_string()
        };
        // Most updates of an icon change nothing here: only a change reads
        // the file again, so as not to write over edits made to it.
        let key = item.key.as_ref();
        if !self
            .file
            .clone()
            .remember(key, command.clone(), title.as_str(), starts)
        {
            return;
        }
        self.reload();
        if self.file.remember(key, command, title, starts) {
            self.save();
        }
    }

    fn forget_key(&mut self, key: &str) {
        self.reload();
        if self.file.forget(key) {
            self.runs.remove(key);
            self.save();
        }
    }
}

/// Remembers a live tray icon kept in a panel; `starts`: in Control Center,
/// whose programs start with the shell.
pub fn remember_live(cx: &mut App, item: &TrayItem, starts: bool) {
    if let Some(entity) = companions(cx) {
        entity.update(cx, |this, _| this.remember(item, starts));
        return;
    }
    let mut file = TrayCompanionsFile::load().0;
    let command = launch_of(item.key.as_ref(), item.command.clone());
    let title = if item.app.is_empty() {
        item.tooltip.lines().next().unwrap_or_default().to_string()
    } else {
        item.app.to_string()
    };
    if file.remember(item.key.as_ref(), command, title, starts)
        && let Err(err) = file.save()
    {
        log::warn!("tray companions: {err:#}");
    }
}

/// Forgets a companion when its icon leaves Control Center.
pub fn forget(cx: &mut App, key: &str) {
    if let Some(entity) = companions(cx) {
        entity.update(cx, |this, _| this.forget_key(key));
        return;
    }
    let mut file = TrayCompanionsFile::load().0;
    if file.forget(key)
        && let Err(err) = file.save()
    {
        log::warn!("tray companions: {err:#}");
    }
}

/// Reads `[[tray]]` again (Reload Settings).
pub fn reload(cx: &mut App) {
    if let Some(entity) = companions(cx) {
        entity.update(cx, |this, _| this.reload());
    }
}

/// The name `config.toml` keeps for a tile; the program's own otherwise.
pub fn title(key: &str, cx: &App) -> Option<String> {
    let entity = companions(cx)?;
    entity.read(cx).file.title(key).map(str::to_owned)
}

/// Placeholder tiles for companions not currently showing an icon.
pub fn placeholders(cx: &App) -> Vec<(String, String, Status)> {
    match companions(cx) {
        Some(entity) => entity.read(cx).placeholders(cx),
        None => Vec::new(),
    }
}

/// Argv to store. A shipped app is the program next to the shell when the
/// tray host has not reported a command yet (Linux status items, until
/// their process is known).
fn launch_of(key: &str, command: Option<Vec<String>>) -> Vec<String> {
    let command = command.unwrap_or_default();
    if !command.is_empty() {
        return command;
    }
    let built_in = model::BUILT_IN.into_iter().find(|b| b.key == key);
    built_in.and_then(|b| b.command()).unwrap_or_default()
}

/// Fills the saved entries of shipped apps that have no command, so a
/// restart starts them instead of leaving the tile Off.
fn repair_built_in(file: &mut TrayCompanionsFile) -> bool {
    let mut changed = false;
    for app in model::BUILT_IN {
        let Some(row) = file.get_mut(app.key).filter(|r| r.command.is_empty()) else {
            continue;
        };
        let Some(command) = app.command() else {
            continue;
        };
        log::info!(
            "tray companions: {} had no command; using {}",
            app.title,
            command.join(" ")
        );
        row.command = command;
        if row.title.is_empty() {
            row.title = app.title.into();
        }
        changed = true;
    }
    changed
}

/// Puts the tray apps shipped with the shell in Control Center, each once:
/// on the first run, and on the first start of a version that has a new one.
fn offer_built_in(
    file: &mut TrayCompanionsFile,
    first_run: bool,
    state: &Entity<ShellState>,
    cx: &mut Context<Companions>,
) {
    let offered = state.read(cx).config.menubar.tiles_offered.clone();
    let mut added = Vec::new();
    for app in model::to_offer(&offered, first_run) {
        if app.needs_x() && crate::xtray::server().is_none() {
            continue;
        }
        let Some(command) = app.command() else {
            continue;
        };
        // Kept there already when the user had put it there.
        file.remember(app.key, command, app.title, true);
        added.push(app);
    }
    // On the first run also with nothing added, so that it is not the
    // first any more.
    if (!added.is_empty() || first_run)
        && let Err(err) = file.save()
    {
        log::warn!("tray companions: {err:#}");
    }
    if added.is_empty() {
        return;
    }
    state.update(cx, |state, _| {
        let menubar = &mut state.config.menubar;
        for app in added {
            if !menubar.control_center.iter().any(|k| k == app.key) {
                menubar.control_center.push(app.key.into());
            }
            menubar.tiles_offered.push(app.program.into());
        }
        let mut on_disk = paw_core::config::Config::load_or_create();
        on_disk.menubar.control_center = menubar.control_center.clone();
        on_disk.menubar.tiles_offered = menubar.tiles_offered.clone();
        if let Err(err) = on_disk.save() {
            log::warn!("saving Control Center items: {err:#}");
        }
    });
}

/// Starts a companion. It goes where widgets go (our X server, with
/// `x11.server` `widgets`): what Control Center keeps running is the
/// shell's own, as widgets are, whatever its tray protocol.
fn spawn(command: &[String]) -> std::io::Result<Child> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| std::io::Error::other("no command"))?;
    let mut cmd = std::process::Command::new(program);
    paw_core::launch::widget_env(cmd.args(args));
    crate::platform::start_kept(&mut cmd)
}
