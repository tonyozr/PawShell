//! The shell's end of the compositor's socket.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use paw_core::gestures::Swipe;
use paw_core::shortcuts::{AppKind, Chord, Deed, Keymap, Pressed};

use crate::ipc::{self, Action, Combo, Event, Pointer, Rect, Reply, Request, State, SurfaceOp};
use crate::keys;

type Watcher = Arc<dyn Fn(&State, &State) + Send + Sync>;
type Call = Arc<dyn Fn() + Send + Sync>;
type Swiped = Arc<dyn Fn(Swipe) + Send + Sync>;

#[derive(Default)]
struct Shortcuts {
    keymap: Keymap,
    suspended: bool,
    /// The kind of app in front they are bound for.
    kind: Option<AppKind>,
    tell: Option<Arc<dyn Fn(Pressed) + Send + Sync>>,
    task_manager: Option<Call>,
}

#[derive(Default)]
struct Clicks {
    calls: HashMap<u64, Call>,
    next: u64,
}

pub struct Client {
    path: std::path::PathBuf,
    asking: Mutex<BufReader<UnixStream>>,
    state: Mutex<Arc<State>>,
    watchers: Mutex<Vec<Watcher>>,
    launcher: Mutex<Option<Call>>,
    swiped: Mutex<Vec<Swiped>>,
    clicks: Mutex<Clicks>,
    shortcuts: Mutex<Shortcuts>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The compositor this process runs on, when it is ours; asked once.
pub fn client() -> Option<&'static Arc<Client>> {
    static CLIENT: OnceLock<Option<Arc<Client>>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let path = std::env::var_os(ipc::SOCKET)?;
            Client::connect(path.as_ref())
                .inspect_err(|err| log::error!("PawShell's compositor: {err:#}"))
                .ok()
        })
        .as_ref()
}

impl Client {
    pub fn connect(path: &std::path::Path) -> anyhow::Result<Arc<Client>> {
        let asking = BufReader::new(UnixStream::connect(path)?);
        let mut watching = BufReader::new(UnixStream::connect(path)?);
        send(watching.get_mut(), &Request::Watch)?;
        let client = Arc::new(Client {
            path: path.into(),
            asking: Mutex::new(asking),
            state: Mutex::default(),
            watchers: Mutex::default(),
            launcher: Mutex::default(),
            swiped: Mutex::default(),
            clicks: Mutex::default(),
            shortcuts: Mutex::default(),
        });
        // What is now comes first: known before anyone asks.
        let Event::State(state) = read(&mut watching)? else {
            anyhow::bail!("the compositor did not begin with its state");
        };
        *lock(&client.state) = Arc::new(state);
        let it = client.clone();
        std::thread::Builder::new()
            .name("paw-wayland".into())
            .spawn(move || {
                loop {
                    match read(&mut watching) {
                        Ok(event) => it.happened(event),
                        Err(err) => {
                            log::error!("PawShell's compositor is gone: {err:#}");
                            return;
                        }
                    }
                }
            })?;
        Ok(client)
    }

    fn happened(&self, event: Event) {
        match event {
            Event::State(state) => {
                let state = Arc::new(state);
                let before = std::mem::replace(&mut *lock(&self.state), state.clone());
                if before.active != state.active {
                    self.bind(false);
                }
                let watchers = lock(&self.watchers).clone();
                for watcher in watchers {
                    watcher(&before, &state);
                }
            }
            Event::Launcher => {
                let call = lock(&self.launcher).clone();
                if let Some(call) = call {
                    call();
                }
            }
            Event::Pressed { over } => {
                if over == Some(std::process::id() as i32) {
                    return;
                }
                let calls: Vec<Call> = lock(&self.clicks).calls.values().cloned().collect();
                for call in calls {
                    call();
                }
            }
            Event::Swipe(swipe) => {
                let calls = lock(&self.swiped).clone();
                for call in calls {
                    call(swipe);
                }
            }
            Event::Combo { combo, repeated } => self.combo(combo, repeated),
            Event::Activity(report) => paw_core::activity::report(report),
        }
    }

    fn combo(&self, combo: Combo, repeated: bool) {
        let shortcuts = lock(&self.shortcuts);
        let tell = shortcuts.tell.clone();
        if combo == keys::TASK_MANAGER {
            let call = shortcuts.task_manager.clone();
            drop(shortcuts);
            if let Some(call) = call.filter(|_| !repeated) {
                call();
            }
            return;
        }
        if let Some(key) = keys::media(combo) {
            drop(shortcuts);
            if let Some(tell) = tell.filter(|_| !repeated || key.repeats()) {
                tell(Pressed::Media(key));
            }
            return;
        }
        let kind = shortcuts.kind.unwrap_or(AppKind::Ordinary);
        let deed = keys::chord(combo).and_then(|c| shortcuts.keymap.find(c, kind));
        drop(shortcuts);
        match deed {
            Some(Deed::Shell { action, back }) if !repeated => {
                if let Some(tell) = tell {
                    tell(Pressed::Action { action, back });
                }
            }
            Some(Deed::Keys(chords)) => {
                self.tell(&Request::Type(
                    chords.into_iter().map(keys::combo).collect(),
                ));
            }
            _ => {}
        }
    }

    /// Asks for the combinations of the keymap that are ours in the app in
    /// front; again only if that is of another kind, unless `anew`.
    fn bind(&self, anew: bool) {
        let state = self.state();
        let front = state.active.and_then(|id| state.window(id));
        let app = front.map_or("", |w| w.app_id.as_str());
        let mut shortcuts = lock(&self.shortcuts);
        let kind = shortcuts.keymap.kind_of(app);
        if !anew && shortcuts.kind == Some(kind) {
            return;
        }
        shortcuts.kind = Some(kind);
        let mut all: Vec<Combo> = keys::media_combos().collect();
        all.push(keys::TASK_MANAGER);
        if !shortcuts.suspended {
            let ours = |c: &Chord| shortcuts.keymap.find(*c, kind).is_some();
            let chords = shortcuts.keymap.chords();
            all.extend(chords.into_iter().filter(ours).map(keys::combo));
        }
        drop(shortcuts);
        self.tell(&Request::Bind(all));
    }

    /// What is now, as last heard.
    /// The socket.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn state(&self) -> Arc<State> {
        lock(&self.state).clone()
    }

    /// Calls `changed` with what was and what is, from a thread of ours.
    pub fn watch(&self, changed: impl Fn(&State, &State) + Send + Sync + 'static) {
        lock(&self.watchers).push(Arc::new(changed));
    }

    /// Calls `swiped` with every step of a swipe on the touchpad.
    pub fn watch_swipes(&self, swiped: impl Fn(Swipe) + Send + Sync + 'static) {
        lock(&self.swiped).push(Arc::new(swiped));
    }

    /// Calls `launcher` when Super is tapped alone, `task_manager` on
    /// Ctrl+Shift+Esc.
    pub fn watch_keys(
        &self,
        launcher: impl Fn() + Send + Sync + 'static,
        task_manager: impl Fn() + Send + Sync + 'static,
    ) {
        *lock(&self.launcher) = Some(Arc::new(launcher));
        lock(&self.shortcuts).task_manager = Some(Arc::new(task_manager));
        self.bind(true);
    }

    pub fn watch_shortcuts(&self, tell: impl Fn(Pressed) + Send + Sync + 'static) {
        lock(&self.shortcuts).tell = Some(Arc::new(tell));
        self.bind(true);
    }

    pub fn set_keymap(&self, keymap: Keymap) {
        lock(&self.shortcuts).keymap = keymap;
        self.bind(true);
    }

    /// Lets go of the shortcuts while Settings asks for a new one.
    pub fn suspend_shortcuts(&self, suspended: bool) {
        lock(&self.shortcuts).suspended = suspended;
        self.bind(true);
    }

    /// Calls `callback` whenever a button goes down outside this process's
    /// windows, until the watch is dropped.
    pub fn watch_foreign_clicks(
        self: &Arc<Self>,
        callback: impl Fn() + Send + Sync + 'static,
    ) -> ClickWatch {
        let mut clicks = lock(&self.clicks);
        let id = clicks.next;
        clicks.next += 1;
        clicks.calls.insert(id, Arc::new(callback));
        ClickWatch {
            client: self.clone(),
            id,
        }
    }

    pub fn ask(&self, request: &Request) -> anyhow::Result<Reply> {
        let mut asking = lock(&self.asking);
        send(asking.get_mut(), request)?;
        read(&mut asking)
    }

    /// Asks for something to be done; what fails is only logged.
    pub fn tell(&self, request: &Request) {
        match self.ask(request) {
            Ok(Reply::Error(err)) => log::warn!("compositor: {err}"),
            Err(err) => log::warn!("compositor: {err:#}"),
            Ok(_) => {}
        }
    }

    pub fn act(&self, id: u64, action: Action) {
        self.tell(&Request::Window { id, action });
    }

    /// Places one of this process's surfaces.
    pub fn place(&self, surface: u32, rect: Rect) {
        let op = SurfaceOp::Place(rect);
        self.tell(&Request::Surface { surface, op });
    }

    pub fn surface(&self, surface: u32, op: SurfaceOp) {
        self.tell(&Request::Surface { surface, op });
    }

    /// The clipboard's text. On a connection of its own: the app that has
    /// it may take its time, or be waiting for us.
    pub fn clipboard(&self) -> Option<String> {
        let mut asking = BufReader::new(UnixStream::connect(&self.path).ok()?);
        send(asking.get_mut(), &Request::Clipboard).ok()?;
        match read(&mut asking).ok()? {
            Reply::Text(text) => text,
            _ => None,
        }
    }

    pub fn pointer(&self) -> Option<Pointer> {
        match self.ask(&Request::Pointer).ok()? {
            Reply::Pointer(pointer) => Some(pointer),
            _ => None,
        }
    }

    /// Pixels as BGRX rows of an area of a window, or of the screen.
    pub fn capture(&self, window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        let mut asking = lock(&self.asking);
        send(asking.get_mut(), &Request::Capture { window, rect }).ok()?;
        let Reply::Pixels(len) = read(&mut asking).ok()? else {
            return None;
        };
        let mut pixels = vec![0; len];
        asking.read_exact(&mut pixels).ok()?;
        Some(pixels)
    }
}

pub struct ClickWatch {
    client: Arc<Client>,
    id: u64,
}

impl Drop for ClickWatch {
    fn drop(&mut self) {
        lock(&self.client.clicks).calls.remove(&self.id);
    }
}

fn send(to: &mut UnixStream, request: &Request) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    to.write_all(&line)?;
    Ok(())
}

fn read<T: serde::de::DeserializeOwned>(from: &mut BufReader<UnixStream>) -> anyhow::Result<T> {
    let mut line = String::new();
    anyhow::ensure!(from.read_line(&mut line)? > 0, "the connection was closed");
    Ok(serde_json::from_str(&line)?)
}
