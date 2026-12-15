//! Tray apps kept in Control Center: remembered like widgets, started by
//! the shell when their icon is not up after sign-in (see
//! `paw_core::tray`).

use std::collections::HashMap;
use std::process::Child;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use paw_core::tray::{self as model, TrayCompanionsFile, THEME_DEMO};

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
        if first_run {
            seed_first_run(&mut file, &state, cx);
        } else if repair_theme_demo(&mut file) {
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

    fn is_up(&self, key: &str, cx: &App) -> bool {
        self.state
            .read(cx)
            .tray
            .iter()
            .any(|t| t.key.as_ref() == key)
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
        } else if companion.autostart && !companion.command.is_empty() {
            Status::Waiting
        } else {
            Status::Off
        }
    }

    /// Companions whose icons should show in Control Center even when the
    /// process is not up yet (placeholder tiles).
    pub fn placeholders(&self, cx: &App) -> Vec<(String, String, Status)> {
        let state = self.state.read(cx);
        self.file
            .trays
            .iter()
            .filter(|t| state.in_control_center(&t.key))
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
                .filter(|t| t.autostart && state.in_control_center(&t.key))
                .filter(|t| !t.command.is_empty())
                .map(|t| (t.key.clone(), t.command.clone()))
                .collect()
        };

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
                    log::warn!(
                        "tray companions: cannot start {}: {err}",
                        command.join(" ")
                    );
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

    fn remember(&mut self, item: &TrayItem) {
        let command = launch_of(item.key.as_ref(), item.command.clone());
        let title = if item.app.is_empty() {
            item.tooltip
                .lines()
                .next()
                .unwrap_or_default()
                .to_string()
        } else {
            item.app.to_string()
        };
        if self.file.remember(item.key.as_ref(), command, title) {
            self.save();
        }
    }

    fn forget_key(&mut self, key: &str) {
        if self.file.forget(key) {
            self.runs.remove(key);
            self.save();
        }
    }
}

/// Remembers a live tray icon kept in Control Center.
pub fn remember_live(cx: &mut App, item: &TrayItem) {
    if let Some(entity) = companions(cx) {
        entity.update(cx, |this, _| this.remember(item));
        return;
    }
    let mut file = TrayCompanionsFile::load().0;
    let command = launch_of(item.key.as_ref(), item.command.clone());
    let title = if item.app.is_empty() {
        item.tooltip
            .lines()
            .next()
            .unwrap_or_default()
            .to_string()
    } else {
        item.app.to_string()
    };
    if file.remember(item.key.as_ref(), command, title)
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

/// Placeholder tiles for companions not currently showing an icon.
pub fn placeholders(cx: &App) -> Vec<(String, String, Status)> {
    match companions(cx) {
        Some(entity) => entity.read(cx).placeholders(cx),
        None => Vec::new(),
    }
}

/// Argv to store. The built-in theme demo is the program next to the
/// shell when the tray host has not reported a command yet (Linux status
/// items, until their process is known).
fn launch_of(key: &str, command: Option<Vec<String>>) -> Vec<String> {
    let command = command.unwrap_or_default();
    if !command.is_empty() {
        return command;
    }
    if key == THEME_DEMO.key {
        return model::theme_demo_command().unwrap_or_default();
    }
    command
}

/// Fills a saved Appearance entry that has no command, so a restart
/// starts it instead of leaving the tile Off.
fn repair_theme_demo(file: &mut TrayCompanionsFile) -> bool {
    let Some(row) = file.get_mut(THEME_DEMO.key) else {
        return false;
    };
    if !row.command.is_empty() {
        return false;
    }
    let Some(command) = model::theme_demo_command() else {
        return false;
    };
    log::info!(
        "tray companions: appearance had no command; using {}",
        command.join(" ")
    );
    row.command = command;
    if row.title.is_empty() {
        row.title = THEME_DEMO.title.into();
    }
    row.autostart = true;
    true
}

fn seed_first_run(
    file: &mut TrayCompanionsFile,
    state: &Entity<ShellState>,
    cx: &mut Context<Companions>,
) {
    let Some(command) = model::theme_demo_command() else {
        // Still record an empty file so first-run does not fire again
        // every start when the demo binary is missing.
        if let Err(err) = file.save() {
            log::warn!("tray companions: {err:#}");
        }
        return;
    };
    file.trays.push(model::TrayCompanion {
        key: THEME_DEMO.key.into(),
        command,
        title: THEME_DEMO.title.into(),
        autostart: true,
    });
    if let Err(err) = file.save() {
        log::warn!("tray companions: {err:#}");
    }
    state.update(cx, |state, _| {
        if !state.in_control_center(THEME_DEMO.key) {
            state
                .config
                .menubar
                .control_center
                .push(THEME_DEMO.key.into());
            let list = state.config.menubar.control_center.clone();
            let mut on_disk = paw_core::config::Config::load_or_create();
            on_disk.menubar.control_center = list;
            if let Err(err) = on_disk.save() {
                log::warn!("saving Control Center items: {err:#}");
            }
        }
    });
}

fn spawn(command: &[String]) -> std::io::Result<Child> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| std::io::Error::other("no command"))?;
    let mut cmd = std::process::Command::new(program);
    paw_core::launch::app_env(cmd.args(args));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
}
