//! The compositor's windows, as the dock and the menu bar have them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use paw_core::{
    AppId, BackendKind, EventSender, IconData, MenuItem, MenuOpen, MenuSearchEntry, ShellEvent,
    WindowBackend, WindowId, WindowInfo,
};
use paw_x11::appmenu::{AppMenus, GtkMenuHints, MenuHints};

use crate::Client;
use crate::ipc::{Action, State, Window};

/// Finds the installed app of a window by its app id and program: its name
/// and the class standing for it.
pub type AppNamer = Box<dyn Fn(&str, Option<&Path>) -> Option<(String, String)> + Send + Sync>;

/// Reads apps' global menus, where the platform can.
pub type Menus = Option<Arc<dyn AppMenus>>;

pub struct WaylandBackend {
    client: Arc<Client>,
    menus: Menus,
}

/// The menus' readers know our windows by these: not XIDs, nor the numbers
/// apps have for them.
const OURS: u32 = 1 << 31;

fn menu_id(id: u64) -> u32 {
    id as u32 | OURS
}

fn menu_hints(window: &Window, state: &State) -> MenuHints {
    let own = state.windows.iter().filter(|w| w.pid == window.pid);
    let before = own.filter(|w| w.id < window.id).count();
    let gtk = window.menu.gtk.clone().map(|gtk| GtkMenuHints {
        bus_name: gtk.bus_name,
        menubar_path: gtk.menubar_path,
        app_menu_path: gtk.app_menu_path,
        application_path: gtk.application_path,
        window_path: gtk.window_path,
    });
    MenuHints {
        dbusmenu: window.menu.dbusmenu.clone(),
        gtk,
        process: Some((window.pid.max(0) as u32, before)),
    }
}

struct Teller {
    events: EventSender,
    namer: AppNamer,
    /// The namer's answers, by app id: windows retitle often.
    names: Mutex<HashMap<String, Option<(String, String)>>>,
}

fn window_id(id: u64) -> WindowId {
    WindowId {
        backend: BackendKind::Wayland,
        raw: id,
    }
}

/// Tells `events` of the windows there are, and from then on.
pub fn start(
    client: &Arc<Client>,
    events: EventSender,
    namer: AppNamer,
    menus: Menus,
) -> WaylandBackend {
    let teller = Arc::new(Teller {
        events,
        namer,
        names: Mutex::default(),
    });
    // A window's menu registered or changed: the shell reads it again.
    if let Some(menus) = &menus {
        let (teller, client) = (teller.clone(), client.clone());
        menus.watch(Box::new(move |menu| {
            let state = client.state();
            for window in &state.windows {
                if menu & OURS == 0 || menu == menu_id(window.id) {
                    let info = teller.describe(window, &state);
                    let _ = teller.events.try_send(ShellEvent::WindowUpserted(info));
                }
            }
        }));
    }
    let nothing = State::default();
    teller.tell(&nothing, &client.state());
    client.watch(move |before, now| teller.tell(before, now));
    WaylandBackend {
        client: client.clone(),
        menus,
    }
}

impl Teller {
    fn tell(&self, before: &State, now: &State) {
        let send = |event| drop(self.events.try_send(event));
        for window in &now.windows {
            let info = self.describe(window, now);
            let was = before.window(window.id).map(|w| self.describe(w, before));
            // With its menu elsewhere the shell reads that again.
            let menu = before.window(window.id).map(|w| &w.menu);
            if was.as_ref() != Some(&info) || menu != Some(&window.menu) {
                send(ShellEvent::WindowUpserted(info));
            }
        }
        for window in &before.windows {
            if now.window(window.id).is_none() {
                send(ShellEvent::WindowRemoved(window_id(window.id)));
            }
        }
        if before.active != now.active {
            send(ShellEvent::ActiveChanged {
                backend: BackendKind::Wayland,
                window: now.active.map(window_id),
            });
        }
        if before.outputs != now.outputs {
            send(ShellEvent::AppearanceChanged);
        }
    }

    fn describe(&self, window: &Window, state: &State) -> WindowInfo {
        let exe_path = exe_of(window.pid);
        let own = if window.app_id.is_empty() {
            &window.title
        } else {
            &window.app_id
        };
        let named = {
            let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
            names
                .entry(own.clone())
                .or_insert_with(|| (self.namer)(own, exe_path.as_deref()))
                .clone()
        };
        let (app_name, class) = named.unwrap_or_else(|| (own.clone(), own.clone()));
        WindowInfo {
            id: window_id(window.id),
            // As on X11: an app is the same one, and its pins hold, in
            // either session.
            app: AppId::x11_class(&class),
            app_name,
            title: window.title.clone(),
            minimized: window.minimized,
            elsewhere: window.desktop != state.desktop,
            exe_path,
        }
    }
}

/// The program of a client; not of our own process, whose windows are X
/// clients' too.
fn exe_of(pid: i32) -> Option<PathBuf> {
    if pid <= 0 || pid == std::process::id() as i32 {
        return None;
    }
    paw_x11::process::program(pid as u32)
}

impl WaylandBackend {
    fn ask<T>(
        &self,
        window: WindowId,
        ask: impl FnOnce(&dyn AppMenus, u32, &MenuHints) -> T,
    ) -> Option<T> {
        let menus = self.menus.as_ref()?;
        let state = self.client.state();
        let window = state.window(window.raw)?;
        // Ours are X clients', whose menus the X server's clients know.
        if window.pid == std::process::id() as i32 {
            return None;
        }
        Some(ask(
            &**menus,
            menu_id(window.id),
            &menu_hints(window, &state),
        ))
    }
}

impl WindowBackend for WaylandBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Wayland
    }

    fn activate(&self, window: WindowId) {
        self.client.act(window.raw, Action::Activate);
    }

    fn minimize(&self, window: WindowId) {
        self.client.act(window.raw, Action::Minimize);
    }

    fn close(&self, window: WindowId) {
        self.client.act(window.raw, Action::Close);
    }

    fn force_quit(&self, window: WindowId) {
        let state = self.client.state();
        let pid = state.window(window.raw).map_or(0, |w| w.pid);
        // Never ourselves: that window is an X client's, asked to go.
        let action = if pid == std::process::id() as i32 {
            Action::Close
        } else {
            Action::Kill
        };
        self.client.act(window.raw, action);
    }

    fn zoom(&self, window: WindowId) {
        self.client.act(window.raw, Action::Zoom);
    }

    fn menu_titles(&self, window: WindowId) -> Vec<String> {
        self.ask(window, |menus, id, hints| menus.titles(id, hints))
            .unwrap_or_default()
    }

    fn menu_items(&self, window: WindowId, index: usize) -> MenuOpen {
        self.ask(window, |menus, id, hints| menus.items(id, hints, index))
            .unwrap_or(MenuOpen::Nothing)
    }

    fn invoke_menu(&self, window: WindowId, command: u64) {
        self.ask(window, |menus, id, _| menus.invoke(id, command));
    }

    fn menu_all(&self, window: WindowId) -> Vec<MenuItem> {
        self.ask(window, |menus, id, hints| menus.all(id, hints))
            .unwrap_or_default()
    }

    fn menu_search(&self, window: WindowId) -> Vec<MenuSearchEntry> {
        let mut entries = Vec::new();
        let all = self.menu_all(window);
        paw_core::menu::collect_search_entries(&all, &mut Vec::new(), &mut entries);
        entries
    }

    fn window_icon(&self, _window: WindowId, _size: u32) -> Option<IconData> {
        // Wayland windows have none: the app's entry does.
        None
    }
}
