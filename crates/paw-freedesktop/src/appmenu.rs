//! Apps' global menus over D-Bus, as Plasma, Budgie and the other desktops
//! with a global menu read them:
//!
//! - `com.canonical.AppMenu.Registrar`, served here: Qt (its own platform
//!   themes), Chromium, Electron and LibreOffice register a window's menu
//!   with it, and only export one when it runs.
//! - `org.kde.kappmenu`, a name owned here: KDE's Qt platform theme exports
//!   menus only while it is on the bus, and names them in the window's
//!   `_KDE_NET_WM_APPMENU_*` properties.
//! - The menus themselves: `com.canonical.dbusmenu` (Qt, KDE, Chromium...)
//!   and GTK's `org.gtk.Menus` with its `org.gtk.Actions`.
//!
//! Where a window's menu is comes from its X properties
//! ([`paw_x11::appmenu::MenuHints`]) or from the registrar.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use paw_core::{MenuItem, MenuItemKind, MenuOpen};
use paw_x11::appmenu::{AppMenus, GtkMenuHints, MenuHints};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// Longest wait for an app's answer: menus are read on the UI thread.
const CALL_TIMEOUT: Duration = Duration::from_millis(400);
const DBUSMENU: &str = "com.canonical.dbusmenu";

type Changed = Box<dyn Fn(u32) + Send + Sync>;

/// Windows registered with the registrar, by the app's bus name and the
/// number it gave: an XID, or on Wayland one of its own.
type Registered = Arc<Mutex<BTreeMap<(String, u32), Menu>>>;

struct Menu {
    path: String,
    /// The app's process, if the bus told.
    pid: Option<u32>,
}

/// Where a window's menu was read from last, and how to run its commands.
#[derive(Clone)]
enum Source {
    /// Command ids are the DBusMenu item ids.
    DBusMenu { service: String, path: String },
    /// Command ids index `commands` (from 1).
    Gtk {
        bus_name: String,
        commands: Vec<GtkCommand>,
    },
}

#[derive(Clone)]
struct GtkCommand {
    /// The `org.gtk.Actions` object and the action's name there.
    path: String,
    action: String,
    target: Option<OwnedValue>,
}

pub struct Menus {
    /// Calls to apps (a short method timeout).
    client: Connection,
    registered: Registered,
    sources: Mutex<HashMap<u32, Source>>,
    /// The titles last shown per window, to tell real changes.
    titles: Mutex<HashMap<u32, (MenuHints, Vec<String>)>>,
    /// GTK menu bars we stay subscribed to: (bus name, path).
    subscribed: Mutex<std::collections::HashSet<(String, String)>>,
    changed: Arc<OnceLock<Changed>>,
}

/// Starts the registrar and returns the menu reader; `None` without a
/// session bus.
pub fn start() -> Option<Arc<Menus>> {
    let client = zbus::blocking::connection::Builder::session()
        .map(|b| b.method_timeout(CALL_TIMEOUT))
        .and_then(|b| b.build())
        .inspect_err(|err| log::warn!("global menus: no session bus: {err}"))
        .ok()?;
    let registered: Registered = Default::default();
    let changed: Arc<OnceLock<Changed>> = Default::default();
    serve_registrar(registered.clone(), changed.clone());
    let menus = Arc::new(Menus {
        client,
        registered,
        sources: Default::default(),
        titles: Default::default(),
        subscribed: Default::default(),
        changed,
    });
    watch_layouts(&menus);
    Some(menus)
}

// The registrar.

struct Registrar {
    registered: Registered,
    changed: Arc<OnceLock<Changed>>,
}

impl Registrar {
    fn changed(&self, window: u32) {
        if let Some(changed) = self.changed.get() {
            changed(window);
        }
    }
}

#[zbus::interface(name = "com.canonical.AppMenu.Registrar")]
impl Registrar {
    async fn register_window(
        &self,
        window_id: u32,
        menu_object_path: OwnedObjectPath,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) {
        let Some(sender) = header.sender() else {
            return;
        };
        let pid = match zbus::fdo::DBusProxy::new(connection).await {
            Ok(bus) => (bus.get_connection_unix_process_id(sender.clone().into()))
                .await
                .ok(),
            Err(_) => None,
        };
        let menu = Menu {
            path: menu_object_path.to_string(),
            pid,
        };
        let key = (sender.to_string(), window_id);
        self.registered.lock().unwrap().insert(key, menu);
        self.changed(window_id);
    }

    fn unregister_window(&self, window_id: u32, #[zbus(header)] header: zbus::message::Header<'_>) {
        let Some(sender) = header.sender() else {
            return;
        };
        let key = (sender.to_string(), window_id);
        if self.registered.lock().unwrap().remove(&key).is_some() {
            self.changed(window_id);
        }
    }

    fn get_menu_for_window(&self, window_id: u32) -> zbus::fdo::Result<(String, OwnedObjectPath)> {
        let registered = self.registered.lock().unwrap();
        let mut all = registered.iter();
        let ((service, _), menu) = all
            .find(|((_, window), _)| *window == window_id)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no menu for this window".into()))?;
        let path = OwnedObjectPath::try_from(menu.path.as_str())
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))?;
        Ok((service.clone(), path))
    }
}

/// Serves the registrar and owns `org.kde.kappmenu`, on a thread of its
/// own; forgets the windows of apps that leave the bus.
fn serve_registrar(registered: Registered, changed: Arc<OnceLock<Changed>>) {
    let spawned = std::thread::Builder::new()
        .name("paw-appmenu".into())
        .spawn(move || {
            let registrar = Registrar {
                registered: registered.clone(),
                changed: changed.clone(),
            };
            let connection = zbus::blocking::connection::Builder::session()
                .and_then(|b| b.serve_at("/com/canonical/AppMenu/Registrar", registrar))
                .and_then(|b| b.build());
            let connection = match connection {
                Ok(connection) => connection,
                Err(err) => {
                    log::warn!("global menus: registrar not started: {err}");
                    return;
                }
            };
            for name in ["com.canonical.AppMenu.Registrar", "org.kde.kappmenu"] {
                // Queued behind another owner (a shell still exiting, or
                // Plasma's menu, which keeps it): the bus hands the name
                // over when that one leaves, and apps register again then.
                let flags = enumflags2::BitFlags::empty();
                match connection.request_name_with_flags(name, flags) {
                    Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
                    Ok(reply) => log::info!("global menus: {name} held by another: {reply:?}"),
                    Err(err) => log::info!("global menus: {name} not taken: {err}"),
                }
            }
            log::info!("global menus: registrar running");
            let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(&connection) else {
                return;
            };
            let Ok(owners) = dbus.receive_name_owner_changed() else {
                return;
            };
            for signal in owners {
                let Ok(args) = signal.args() else {
                    continue;
                };
                if args.new_owner().is_some() {
                    continue;
                }
                let gone = args.name().to_string();
                let windows: Vec<u32> = {
                    let mut registered = registered.lock().unwrap();
                    let mut windows = Vec::new();
                    registered.retain(|(service, window), _| {
                        let stays = *service != gone;
                        if !stays {
                            windows.push(*window);
                        }
                        stays
                    });
                    windows
                };
                if let Some(changed) = changed.get() {
                    windows.iter().for_each(|w| changed(*w));
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("global menus thread: {err}");
    }
}

/// Menus whose layout changes (an app adds or renames a title, or fills
/// its menu late, as LibreOffice does) are read again; the shell hears of
/// it when the titles differ.
fn watch_layouts(menus: &Arc<Menus>) {
    // DBusMenu tells everyone; GTK tells the subscribers of the menu
    // (`Menus::subscribe`).
    watch_signal(menus, DBUSMENU, "LayoutUpdated");
    watch_signal(menus, "org.gtk.Menus", "Changed");
}

fn watch_signal(menus: &Arc<Menus>, interface: &'static str, member: &'static str) {
    let weak = Arc::downgrade(menus);
    let client = menus.client.clone();
    let spawned = std::thread::Builder::new()
        .name("paw-appmenu-watch".into())
        .spawn(move || {
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(interface)
                .and_then(|r| r.member(member))
                .map(|r| r.build());
            let Ok(rule) = rule else {
                return;
            };
            let Ok(stream) = zbus::blocking::MessageIterator::for_match_rule(rule, &client, None)
            else {
                return;
            };
            for message in stream.flatten() {
                let Some(menus) = weak.upgrade() else {
                    return;
                };
                let header = message.header();
                let (Some(sender), Some(path)) = (header.sender(), header.path()) else {
                    continue;
                };
                menus.menu_changed(sender.as_str(), path.as_str());
            }
        });
    if let Err(err) = spawned {
        log::error!("global menus watch thread: {err}");
    }
}

impl AppMenus for Menus {
    fn watch(&self, changed: Box<dyn Fn(u32) + Send + Sync>) {
        let _ = self.changed.set(changed);
    }

    fn titles(&self, window: u32, hints: &MenuHints) -> Vec<String> {
        let titles = self.read_titles(window, hints);
        let mut known = self.titles.lock().unwrap();
        if self.locate(window, hints).is_some() {
            known.insert(window, (hints.clone(), titles.clone()));
        } else {
            known.remove(&window);
        }
        titles
    }

    fn items(&self, window: u32, hints: &MenuHints, index: usize) -> MenuOpen {
        match self.locate(window, hints) {
            Some(Located::DBusMenu(service, path)) => {
                self.remember(
                    window,
                    Source::DBusMenu {
                        service: service.clone(),
                        path: path.clone(),
                    },
                );
                let Some(root) = self.dbusmenu().layout(&service, &path, 0, 1) else {
                    return MenuOpen::Nothing;
                };
                let Some(title) = visible(&root.children).nth(index) else {
                    return MenuOpen::Nothing;
                };
                if !title.is_submenu() {
                    self.dbusmenu().click(&service, &path, title.id);
                    return MenuOpen::Invoked;
                }
                let menu = self.dbusmenu().open_dbusmenu(&service, &path, title.id);
                MenuOpen::Items(
                    menu.map(|n| dbusmenu_items(&n.children))
                        .unwrap_or_default(),
                )
            }
            Some(Located::Gtk(gtk)) => {
                let Some(bar) = self.gtk_menubar(window, &gtk) else {
                    return MenuOpen::Nothing;
                };
                match bar.into_iter().nth(index) {
                    Some(MenuItem {
                        kind: MenuItemKind::Submenu(items),
                        ..
                    }) => MenuOpen::Items(items),
                    Some(MenuItem {
                        kind: MenuItemKind::Command(id),
                        ..
                    }) => {
                        self.invoke(window, id);
                        MenuOpen::Invoked
                    }
                    _ => MenuOpen::Nothing,
                }
            }
            None => MenuOpen::Nothing,
        }
    }

    fn invoke(&self, window: u32, command: u64) {
        let source = self.sources.lock().unwrap().get(&window).cloned();
        match source {
            Some(Source::DBusMenu { service, path }) => {
                self.dbusmenu().click(&service, &path, command as i32);
            }
            Some(Source::Gtk { bus_name, commands }) => {
                let Some(c) = (command as usize)
                    .checked_sub(1)
                    .and_then(|i| commands.get(i))
                else {
                    return;
                };
                let parameter: Vec<Value> = c
                    .target
                    .iter()
                    .filter_map(|t| t.try_clone().ok().map(Value::from))
                    .collect();
                let platform_data: HashMap<&str, Value> = HashMap::new();
                let result = self.client.call_method(
                    Some(bus_name.as_str()),
                    c.path.as_str(),
                    Some("org.gtk.Actions"),
                    "Activate",
                    &(c.action.as_str(), parameter, platform_data),
                );
                if let Err(err) = result {
                    log::warn!("global menus: {}: {err}", c.action);
                }
            }
            None => {}
        }
    }

    fn all(&self, window: u32, hints: &MenuHints) -> Vec<MenuItem> {
        match self.locate(window, hints) {
            Some(Located::DBusMenu(service, path)) => {
                self.remember(
                    window,
                    Source::DBusMenu {
                        service: service.clone(),
                        path: path.clone(),
                    },
                );
                let Some(root) = self.dbusmenu().layout(&service, &path, 0, 1) else {
                    return Vec::new();
                };
                visible(&root.children)
                    .map(|title| {
                        if title.is_submenu() {
                            let children = self
                                .dbusmenu()
                                .open_dbusmenu(&service, &path, title.id)
                                .map(|n| dbusmenu_items(&n.children))
                                .unwrap_or_default();
                            MenuItem::submenu(strip_mnemonic(&title.label()), children)
                        } else {
                            dbusmenu_item(title)
                        }
                    })
                    .collect()
            }
            Some(Located::Gtk(gtk)) => self.gtk_menubar(window, &gtk).unwrap_or_default(),
            None => Vec::new(),
        }
    }
}

enum Located {
    DBusMenu(String, String),
    Gtk(GtkMenuHints),
}

impl Menus {
    /// Where the window's menu is: its own properties first, then the
    /// registrar.
    fn locate(&self, window: u32, hints: &MenuHints) -> Option<Located> {
        if let Some((service, path)) = &hints.dbusmenu {
            return Some(Located::DBusMenu(service.clone(), path.clone()));
        }
        if let Some(gtk) = hints.gtk.as_ref().filter(|g| g.menubar_path.is_some()) {
            return Some(Located::Gtk(gtk.clone()));
        }
        let registered = self.registered.lock().unwrap();
        let mut all = registered.iter();
        let found = match hints.process {
            None => all.find(|((_, w), _)| *w == window),
            // By the order its windows came in: the last one for those
            // beyond.
            Some((pid, nth)) => {
                let own = all.filter(|(_, menu)| menu.pid == Some(pid));
                own.take(nth + 1).last()
            }
        };
        found.map(|((service, _), menu)| Located::DBusMenu(service.clone(), menu.path.clone()))
    }

    /// The menu at (`service`, `path`) changed: the windows showing it
    /// whose titles are now different are read again by the shell.
    fn menu_changed(&self, service: &str, path: &str) {
        let windows: Vec<(u32, MenuHints, Vec<String>)> = self
            .titles
            .lock()
            .unwrap()
            .iter()
            .map(|(w, (hints, titles))| (*w, hints.clone(), titles.clone()))
            .collect();
        for (window, hints, old) in windows {
            let here = match self.locate(window, &hints) {
                Some(Located::DBusMenu(s, p)) => s == service && p == path,
                Some(Located::Gtk(gtk)) => {
                    gtk.bus_name == service && gtk.menubar_path.as_deref() == Some(path)
                }
                None => false,
            };
            if !here {
                continue;
            }
            let titles = self.read_titles(window, &hints);
            if titles != old {
                if let Some((_, known)) = self.titles.lock().unwrap().get_mut(&window) {
                    *known = titles;
                }
                if let Some(changed) = self.changed.get() {
                    changed(window);
                }
            }
        }
    }

    fn remember(&self, window: u32, source: Source) {
        self.sources.lock().unwrap().insert(window, source);
    }

    fn read_titles(&self, window: u32, hints: &MenuHints) -> Vec<String> {
        match self.locate(window, hints) {
            Some(Located::DBusMenu(service, path)) => {
                self.remember(
                    window,
                    Source::DBusMenu {
                        service: service.clone(),
                        path: path.clone(),
                    },
                );
                self.dbusmenu()
                    .layout(&service, &path, 0, 1)
                    .map(|root| {
                        visible(&root.children)
                            .map(|n| strip_mnemonic(&n.label()))
                            .filter(|t| !t.is_empty())
                            .collect()
                    })
                    .unwrap_or_default()
            }
            Some(Located::Gtk(gtk)) => self
                .gtk_menubar(window, &gtk)
                .unwrap_or_default()
                .into_iter()
                .map(|item| item.label)
                .collect(),
            None => Vec::new(),
        }
    }

    fn dbusmenu(&self) -> DbusMenu<'_> {
        DbusMenu {
            client: &self.client,
        }
    }
}

/// DBusMenu transport shared by global menus and status icons.
pub(crate) struct DbusMenu<'a> {
    pub(crate) client: &'a Connection,
}

impl DbusMenu<'_> {
    pub(crate) fn items(&self, service: &str, path: &str) -> Vec<MenuItem> {
        self.open_dbusmenu(service, path, 0)
            .map(|n| dbusmenu_items(&n.children))
            .unwrap_or_default()
    }

    fn layout(&self, service: &str, path: &str, parent: i32, depth: i32) -> Option<Node> {
        let properties: Vec<&str> = Vec::new();
        let reply = self
            .client
            .call_method(
                Some(service),
                path,
                Some(DBUSMENU),
                "GetLayout",
                &(parent, depth, properties),
            )
            .inspect_err(|err| log::debug!("global menus: GetLayout {service}{path}: {err}"))
            .ok()?;
        let (_revision, layout): (u32, RawNode) = reply.body().deserialize().ok()?;
        Some(Node::from_parts(layout))
    }

    /// Lets the app fill the menu `id` (Qt does it only then), and reads
    /// it with its submenus, filling those the same way.
    fn open_dbusmenu(&self, service: &str, path: &str, id: i32) -> Option<Node> {
        self.about_to_show(service, path, id);
        let mut node = self.layout(service, path, id, -1)?;
        self.fill_submenus(service, path, &mut node, 0);
        Some(node)
    }

    fn fill_submenus(&self, service: &str, path: &str, node: &mut Node, depth: usize) {
        if depth > 4 {
            return;
        }
        for child in &mut node.children {
            if child.is_submenu() && child.children.is_empty() {
                self.about_to_show(service, path, child.id);
                if let Some(filled) = self.layout(service, path, child.id, -1) {
                    child.children = filled.children;
                }
            }
            self.fill_submenus(service, path, child, depth + 1);
        }
    }

    fn about_to_show(&self, service: &str, path: &str, id: i32) {
        let _ = self
            .client
            .call_method(Some(service), path, Some(DBUSMENU), "AboutToShow", &(id,));
    }

    pub(crate) fn click(&self, service: &str, path: &str, id: i32) {
        let timestamp: u32 = 0;
        let result = self.client.call_method(
            Some(service),
            path,
            Some(DBUSMENU),
            "Event",
            &(id, "clicked", Value::from(0i32), timestamp),
        );
        if let Err(err) = result {
            log::warn!("global menus: clicking {id} in {service}{path}: {err}");
        }
    }
}

impl Menus {
    // GTK.

    /// The menu bar of a GTK app as menu items, each title a submenu; its
    /// commands become the window's commands.
    fn gtk_menubar(&self, window: u32, gtk: &GtkMenuHints) -> Option<Vec<MenuItem>> {
        let bus = gtk.bus_name.as_str();
        let menubar = gtk.menubar_path.as_deref()?;
        self.subscribe(bus, menubar);
        let menus = self.gtk_menus(bus, menubar)?;
        let mut actions: HashMap<String, (String, ActionState)> = HashMap::new();
        for (prefix, path) in [
            ("app", gtk.application_path.as_deref()),
            ("win", gtk.window_path.as_deref()),
            ("unity", Some(menubar)),
        ] {
            let Some(path) = path else {
                continue;
            };
            for (name, state) in self.gtk_actions(bus, path) {
                actions.insert(format!("{prefix}.{name}"), (path.to_string(), state));
            }
        }
        let mut builder = GtkBuilder {
            menus: &menus,
            actions: &actions,
            commands: Vec::new(),
        };
        // The bar's titles may sit in sections: no separators between them.
        let mut bar = builder.items(0, 0, 0);
        bar.retain(|item| !matches!(item.kind, MenuItemKind::Separator));
        // LibreOffice has all of its titles there twice.
        let mut titles = std::collections::HashSet::new();
        bar.retain(|item| titles.insert(item.label.clone()));
        let commands = builder.commands;
        self.remember(
            window,
            Source::Gtk {
                bus_name: bus.to_string(),
                commands,
            },
        );
        Some(bar)
    }

    /// Keeps a subscription to the bar's own menus (group 0) while the app
    /// runs: GTK reports changes only to subscribers.
    fn subscribe(&self, bus: &str, path: &str) {
        let key = (bus.to_string(), path.to_string());
        if !self.subscribed.lock().unwrap().insert(key) {
            return;
        }
        let _ = self.client.call_method(
            Some(bus),
            path,
            Some("org.gtk.Menus"),
            "Start",
            &(vec![0u32],),
        );
    }

    /// Every menu of the object, by (group, menu): subscribes to group 0
    /// and to whatever groups it leads to, then lets go.
    fn gtk_menus(&self, bus: &str, path: &str) -> Option<GtkMenus> {
        let mut menus: GtkMenus = HashMap::new();
        let mut pending = vec![0u32];
        let mut started = Vec::new();
        while let Some(group) = pending.pop() {
            if started.contains(&group) {
                continue;
            }
            started.push(group);
            let reply = self
                .client
                .call_method(
                    Some(bus),
                    path,
                    Some("org.gtk.Menus"),
                    "Start",
                    &(vec![group],),
                )
                .inspect_err(|err| log::debug!("global menus: org.gtk.Menus {bus}{path}: {err}"))
                .ok()?;
            let groups: Vec<GtkMenuGroup> = reply.body().deserialize().ok()?;
            for (g, m, items) in groups {
                for item in &items {
                    for key in [":section", ":submenu"] {
                        if let Some((g2, _)) = item.get(key).and_then(pair) {
                            pending.push(g2);
                        }
                    }
                }
                menus.insert((g, m), items);
            }
        }
        let _ = self
            .client
            .call_method(Some(bus), path, Some("org.gtk.Menus"), "End", &(started,));
        Some(menus)
    }

    fn gtk_actions(&self, bus: &str, path: &str) -> HashMap<String, ActionState> {
        let reply =
            self.client
                .call_method(Some(bus), path, Some("org.gtk.Actions"), "DescribeAll", &());
        let Ok(reply) = reply else {
            return HashMap::new();
        };
        let described: zbus::Result<GtkActionList> = reply.body().deserialize();
        described
            .map(|all| {
                all.into_iter()
                    .map(|(name, (enabled, _, state))| {
                        let state = state.into_iter().next();
                        (name, ActionState { enabled, state })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

// DBusMenu layouts.

/// An item as `GetLayout` sends it: id, properties, children (`(ia{sv}av)`).
type RawNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
/// `org.gtk.Menus.Start`'s answer: (group, menu, items).
type GtkMenuGroup = (u32, u32, Vec<HashMap<String, OwnedValue>>);
/// `org.gtk.Actions.DescribeAll`: name → (enabled, parameter type, state).
type GtkActionList = HashMap<String, (bool, zbus::zvariant::Signature, Vec<OwnedValue>)>;

struct Node {
    id: i32,
    properties: HashMap<String, OwnedValue>,
    children: Vec<Node>,
}

impl Node {
    fn from_parts((id, properties, children): RawNode) -> Node {
        Node {
            id,
            properties,
            children: children
                .iter()
                .filter_map(|c| Node::from_value(c))
                .collect(),
        }
    }

    fn from_value(value: &Value) -> Option<Node> {
        if let Value::Value(inner) = value {
            return Node::from_value(inner);
        }
        let parts: RawNode = value.try_clone().ok()?.try_into().ok()?;
        Some(Node::from_parts(parts))
    }

    fn string(&self, key: &str) -> Option<&str> {
        match self.properties.get(key).map(|v| &**v) {
            Some(Value::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }

    fn bool(&self, key: &str, default: bool) -> bool {
        match self.properties.get(key).map(|v| &**v) {
            Some(Value::Bool(b)) => *b,
            _ => default,
        }
    }

    fn label(&self) -> String {
        self.string("label").unwrap_or_default().to_string()
    }

    fn is_separator(&self) -> bool {
        self.string("type") == Some("separator")
    }

    fn is_submenu(&self) -> bool {
        self.string("children-display") == Some("submenu") || !self.children.is_empty()
    }

    fn checked(&self) -> bool {
        self.string("toggle-type").is_some()
            && matches!(
                self.properties.get("toggle-state").map(|v| &**v),
                Some(Value::I32(1))
            )
    }

    /// The first key combination: `[["Control", "S"]]` → "Ctrl+S".
    fn shortcut(&self) -> Option<String> {
        let Some(Value::Array(combos)) = self.properties.get("shortcut").map(|v| &**v) else {
            return None;
        };
        let Value::Array(keys) = combos.iter().next()? else {
            return None;
        };
        let keys: Vec<String> = keys
            .iter()
            .filter_map(|k| match k {
                Value::Str(s) => Some(key_name(s.as_str())),
                _ => None,
            })
            .collect();
        (!keys.is_empty()).then(|| keys.join("+"))
    }
}

fn visible(nodes: &[Node]) -> impl Iterator<Item = &Node> {
    nodes.iter().filter(|n| n.bool("visible", true))
}

fn dbusmenu_items(nodes: &[Node]) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = visible(nodes).map(dbusmenu_item).collect();
    tidy_separators(&mut items);
    items
}

fn dbusmenu_item(node: &Node) -> MenuItem {
    if node.is_separator() {
        return MenuItem::separator();
    }
    let label = strip_mnemonic(&node.label());
    let mut item = if node.is_submenu() {
        MenuItem::submenu(label, dbusmenu_items(&node.children))
    } else {
        MenuItem::command(label, node.id as u64)
    };
    item.enabled = node.bool("enabled", true);
    item.checked = node.checked();
    item.shortcut = node.shortcut();
    item
}

// GTK menus.

type GtkMenus = HashMap<(u32, u32), Vec<HashMap<String, OwnedValue>>>;

struct ActionState {
    enabled: bool,
    state: Option<OwnedValue>,
}

struct GtkBuilder<'a> {
    menus: &'a GtkMenus,
    /// By full name (`app.quit`): its `org.gtk.Actions` object and state.
    actions: &'a HashMap<String, (String, ActionState)>,
    commands: Vec<GtkCommand>,
}

impl GtkBuilder<'_> {
    /// The items of menu (group, menu); sections inline, between
    /// separators.
    fn items(&mut self, group: u32, menu: u32, depth: usize) -> Vec<MenuItem> {
        let Some(entries) = self.menus.get(&(group, menu)) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for entry in entries {
            if depth > 8 {
                break;
            }
            if let Some((g, m)) = entry.get(":section").and_then(pair) {
                let section = self.items(g, m, depth + 1);
                if !section.is_empty() {
                    items.push(MenuItem::separator());
                    items.extend(section);
                    items.push(MenuItem::separator());
                }
                continue;
            }
            let label = strip_mnemonic(&string(entry, "label").unwrap_or_default());
            if let Some((g, m)) = entry.get(":submenu").and_then(pair) {
                items.push(MenuItem::submenu(label, self.items(g, m, depth + 1)));
                continue;
            }
            let Some(action) = string(entry, "action") else {
                items.push(MenuItem::command(label, 0).disabled());
                continue;
            };
            let target = entry.get("target").and_then(|t| t.try_clone().ok());
            let known = self.actions.get(&action);
            let enabled = known.is_some_and(|(_, a)| a.enabled);
            let checked = known
                .and_then(|(_, a)| a.state.as_ref())
                .is_some_and(|state| match (&**state, &target) {
                    (Value::Bool(b), None) => *b,
                    (state, Some(target)) => state == &**target,
                    _ => false,
                });
            let path = known.map(|(path, _)| path.clone()).unwrap_or_default();
            let name = action.split_once('.').map_or(action.as_str(), |(_, n)| n);
            self.commands.push(GtkCommand {
                path,
                action: name.to_string(),
                target,
            });
            let mut item = MenuItem::command(label, self.commands.len() as u64);
            item.enabled = enabled;
            item.checked = checked;
            item.shortcut = string(entry, "accel").and_then(|a| accel_text(&a));
            items.push(item);
        }
        tidy_separators(&mut items);
        items
    }
}

fn string(entry: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    match entry.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => Some(s.to_string()),
        _ => None,
    }
}

/// A `(uu)` reference to a menu.
fn pair(value: &OwnedValue) -> Option<(u32, u32)> {
    value.try_clone().ok()?.try_into().ok()
}

// Text.

/// "_File" → "File", "__" → "_" (mnemonics, GTK and DBusMenu alike).
fn strip_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                out.push('_');
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn key_name(key: &str) -> String {
    match key {
        "Control" | "Primary" | "Ctrl" => "Ctrl".into(),
        "Super" | "Meta" => "Super".into(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k => {
            let mut c = k.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// GTK's "<Primary><Shift>s" → "Ctrl+Shift+S".
fn accel_text(accel: &str) -> Option<String> {
    let mut rest = accel;
    let mut parts = Vec::new();
    while let Some(stripped) = rest.strip_prefix('<') {
        let (modifier, after) = stripped.split_once('>')?;
        parts.push(key_name(modifier));
        rest = after;
    }
    if rest.is_empty() {
        return None;
    }
    parts.push(key_name(rest));
    Some(parts.join("+"))
}

/// No separator first, last or twice in a row.
fn tidy_separators(items: &mut Vec<MenuItem>) {
    let sep = |i: &MenuItem| matches!(i.kind, MenuItemKind::Separator);
    let mut tidy: Vec<MenuItem> = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        if sep(&item) && tidy.last().is_none_or(sep) {
            continue;
        }
        tidy.push(item);
    }
    while tidy.last().is_some_and(sep) {
        tidy.pop();
    }
    *items = tidy;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mnemonics_and_accels() {
        assert_eq!(strip_mnemonic("_File"), "File");
        assert_eq!(strip_mnemonic("Save__As"), "Save_As");
        assert_eq!(
            accel_text("<Primary><Shift>s").as_deref(),
            Some("Ctrl+Shift+S")
        );
        assert_eq!(accel_text("F5").as_deref(), Some("F5"));
        assert_eq!(key_name("Delete"), "Delete");
    }

    #[test]
    fn separators() {
        let mut items = vec![
            MenuItem::separator(),
            MenuItem::command("a", 1),
            MenuItem::separator(),
            MenuItem::separator(),
            MenuItem::command("b", 2),
            MenuItem::separator(),
        ];
        tidy_separators(&mut items);
        let labels: Vec<_> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["a", "", "b"]);
    }
}
