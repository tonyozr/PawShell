//! StatusNotifierWatcher and its local host. All calls to applications
//! happen on a worker, outside the UI and the bus dispatcher.
use paw_core::{EventSender, IconData, ShellEvent, TrayClick, TrayIcon};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;
use zbus::{
    blocking::{Connection, MessageIterator},
    zvariant::OwnedValue,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Properties = HashMap<String, OwnedValue>;
static COMMANDS: OnceLock<mpsc::Sender<Command>> = OnceLock::new();

enum Command {
    Register(String, String),
    Changed(String, String),
    Gone(String, String),
    Click(u64, TrayClick, (i32, i32)),
    Select(u64, i32),
}

#[derive(Clone, Default)]
struct Watcher {
    names: Arc<Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let invalid = || zbus::fdo::Error::InvalidArgs("expected bus name or object path".into());
        let (bus, path) = if service.starts_with('/') {
            zbus::zvariant::ObjectPath::try_from(service).map_err(|_| invalid())?;
            (header.sender().ok_or_else(invalid)?.to_string(), service)
        } else {
            zbus::names::BusName::try_from(service).map_err(|_| invalid())?;
            (service.to_owned(), "/StatusNotifierItem")
        };
        COMMANDS
            .get()
            .unwrap()
            .send(Command::Register(bus, path.into()))
            .map_err(|_| zbus::fdo::Error::Failed("tray stopped".into()))
    }
    fn register_status_notifier_host(&self, _service: &str) {}
    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.names.lock().unwrap().clone()
    }
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
}

pub fn start(events: EventSender) {
    let (tx, rx) = mpsc::channel();
    if COMMANDS.set(tx).is_err() {
        return;
    }
    std::thread::spawn(move || {
        if let Err(err) = run(events, rx) {
            log::info!("StatusNotifier tray unavailable: {err}");
        }
    });
}

pub fn select(id: u64, command: u64) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(Command::Select(id, command as i32));
    }
}

pub fn click(id: u64, kind: TrayClick, at: (i32, i32)) {
    if let Some(tx) = COMMANDS.get() {
        let _ = tx.send(Command::Click(id, kind, at));
    }
}

struct Item {
    id: u64,
    bus: String,
    owner: String,
    path: String,
    menu_only: bool,
    menu: Option<String>,
    /// How the owning process was started, read once from its pid.
    command: Option<Vec<String>>,
}

fn run(events: EventSender, rx: mpsc::Receiver<Command>) -> anyhow::Result<()> {
    let watcher = Watcher::default();
    let c = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .serve_at(PATH, watcher.clone())?
        .build()?;
    let mut streams = Vec::new();
    for interface in [
        ITEM,
        "org.freedesktop.DBus",
        "org.freedesktop.DBus.Properties",
    ] {
        let mut rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(interface)?;
        if interface == "org.freedesktop.DBus" {
            rule = rule
                .sender("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?;
        }
        if interface == "org.freedesktop.DBus.Properties" {
            rule = rule.arg(0, ITEM)?;
        }
        streams.push(MessageIterator::for_match_rule(rule.build(), &c, None)?);
    }
    let flags = zbus::fdo::RequestNameFlags::DoNotQueue.into();
    anyhow::ensure!(
        c.request_name_with_flags(WATCHER, flags)? == zbus::fdo::RequestNameReply::PrimaryOwner,
        "another watcher is running"
    );
    for stream in streams {
        std::thread::spawn(move || {
            for msg in stream.flatten() {
                let h = msg.header();
                let command = if h
                    .interface()
                    .is_some_and(|i| i.as_str() == "org.freedesktop.DBus")
                {
                    let Ok((name, old, _)) = msg.body().deserialize::<(String, String, String)>()
                    else {
                        continue;
                    };
                    if old.is_empty() {
                        continue;
                    }
                    Command::Gone(name, old)
                } else if let (Some(sender), Some(path)) = (h.sender(), h.path()) {
                    Command::Changed(sender.to_string(), path.to_string())
                } else {
                    continue;
                };
                if COMMANDS.get().unwrap().send(command).is_err() {
                    break;
                }
            }
        });
    }
    let dbus = zbus::blocking::fdo::DBusProxy::new(&c)?;
    let mut items = HashMap::<String, Item>::new();
    // XEmbed uses the low 32 bits for XIDs.
    let mut next = 1u64 << 32;
    for command in rx {
        match command {
            Command::Register(bus, path) => {
                let name = format!("{bus}{path}");
                let Ok(owner) = dbus.get_name_owner(bus.as_str().try_into()?) else {
                    continue;
                };
                // Registration may race the old owner's NameOwnerChanged.
                if items
                    .get(&name)
                    .is_some_and(|item| item.owner != owner.as_str())
                {
                    let item = items.remove(&name).unwrap();
                    let _ = events.send_blocking(ShellEvent::TrayRemoved(item.id));
                    watcher.names.lock().unwrap().retain(|n| n != &name);
                }
                let item = items.entry(name.clone()).or_insert_with(|| {
                    next += 1;
                    watcher.names.lock().unwrap().push(name.clone());
                    let _ = c.emit_signal(
                        None::<&str>,
                        PATH,
                        WATCHER,
                        "StatusNotifierItemRegistered",
                        &(name,),
                    );
                    Item {
                        id: next,
                        bus,
                        owner: owner.to_string(),
                        path,
                        menu_only: false,
                        menu: None,
                        command: None,
                    }
                });
                item.refresh(&c, &events);
            }
            Command::Changed(sender, path) => {
                for item in items
                    .values_mut()
                    .filter(|i| i.owner == sender && i.path == path)
                {
                    item.refresh(&c, &events);
                }
            }
            Command::Gone(bus, old) => items.retain(|name, item| {
                if item.owner != old || (item.bus != bus && item.owner != bus) {
                    return true;
                }
                watcher.names.lock().unwrap().retain(|n| n != name);
                let _ = c.emit_signal(
                    None::<&str>,
                    PATH,
                    WATCHER,
                    "StatusNotifierItemUnregistered",
                    &(name,),
                );
                let _ = events.send_blocking(ShellEvent::TrayRemoved(item.id));
                false
            }),
            Command::Select(id, command) => {
                if let Some(item) = items.values().find(|i| i.id == id)
                    && let Some(path) = &item.menu
                {
                    crate::appmenu::DbusMenu { client: &c }.click(&item.owner, path, command);
                }
            }
            Command::Click(id, kind, at) => {
                if let Some(item) = items.values().find(|i| i.id == id) {
                    let method = if item.menu_only || kind == TrayClick::Secondary {
                        if let Some(path) = &item.menu {
                            let items =
                                crate::appmenu::DbusMenu { client: &c }.items(&item.owner, path);
                            if !items.is_empty() {
                                let _ =
                                    events.send_blocking(ShellEvent::TrayMenu { id, at, items });
                                continue;
                            }
                        }
                        "ContextMenu"
                    } else {
                        "Activate"
                    };
                    let _ = c.call_method(
                        Some(item.owner.as_str()),
                        item.path.as_str(),
                        Some(ITEM),
                        method,
                        &at,
                    );
                }
            }
        }
    }
    Ok(())
}

impl Item {
    fn refresh(&mut self, c: &Connection, events: &EventSender) {
        let Ok(reply) = c.call_method(
            Some(self.owner.as_str()),
            self.path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &(ITEM,),
        ) else {
            return;
        };
        let Ok(mut props) = reply.body().deserialize::<Properties>() else {
            return;
        };
        let string = |key: &str| {
            props
                .get(key)
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or_default()
                .to_owned()
        };
        let status = string("Status");
        if status == "Passive" {
            let _ = events.send_blocking(ShellEvent::TrayRemoved(self.id));
            return;
        }
        let id = string("Id");
        let theme_path = string("IconThemePath");
        let mut app = string("Title");
        if app.is_empty() {
            app = id.clone()
        }
        self.menu = props
            .remove("Menu")
            .and_then(|v| zbus::zvariant::OwnedObjectPath::try_from(v).ok())
            .map(|p| p.to_string())
            .filter(|p| p != "/NO_DBUSMENU");
        self.menu_only = props
            .get("ItemIsMenu")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let mut icon = None;
        for prefix in if status == "NeedsAttention" {
            &["AttentionIcon", "Icon"][..]
        } else {
            &["Icon"][..]
        } {
            icon = props
                .remove(&format!("{prefix}Pixmap"))
                .and_then(|v| Pixmaps::try_from(v).ok())
                .and_then(pixmap)
                .or_else(|| {
                    props
                        .get(&format!("{prefix}Name"))
                        .and_then(|v| <&str>::try_from(v).ok())
                        .filter(|s| !s.is_empty())
                        .and_then(|name| named_icon(name, &theme_path))
                });
            if icon.is_some() {
                break;
            }
        }
        let tooltip = props
            .remove("ToolTip")
            .and_then(|v| <(String, Pixmaps, String, String)>::try_from(v).ok())
            .map(|(_, _, title, body)| format!("{title}\n{body}").trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| app.clone());
        if self.command.is_none() {
            self.command = connection_command(c, &self.owner);
        }
        let _ = events.send_blocking(ShellEvent::TrayUpserted(TrayIcon {
            id: self.id,
            key: format!("sni:{id}#{}", self.path),
            app,
            tooltip,
            icon,
            command: self.command.clone(),
        }));
    }
}

/// The process behind a StatusNotifierItem, from its bus connection.
fn connection_command(c: &Connection, owner: &str) -> Option<Vec<String>> {
    let dbus = zbus::blocking::fdo::DBusProxy::new(c).ok()?;
    let name = zbus::names::BusName::try_from(owner).ok()?;
    let pid = dbus.get_connection_unix_process_id(name).ok()?;
    paw_x11::process_command(pid)
}

// AppIndicator clients may supply a private directory of icons.
fn named_icon(name: &str, theme_path: &str) -> Option<IconData> {
    let dir = std::path::Path::new(theme_path);
    if dir.is_absolute() && !name.contains('/') {
        for suffix in [".png", ".svg", ""] {
            let path = dir.join(format!("{name}{suffix}"));
            if path.is_file()
                && let Some(icon) = crate::icons::render(&path, 32)
            {
                return Some(icon);
            }
        }
    }
    crate::icons::load(&[name], 32)
}

fn pixmap(images: Pixmaps) -> Option<IconData> {
    let (w, h, mut bgra) = images
        .into_iter()
        .filter(|(w, h, data)| {
            (1..=1024).contains(w) && (1..=1024).contains(h) && data.len() == (w * h * 4) as usize
        })
        .min_by_key(|(w, h, _)| w.max(h).abs_diff(32))?;
    // SNI pixels are ARGB in network byte order.
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.reverse()
    }
    Some(IconData {
        width: w as u32,
        height: h as u32,
        bgra,
    })
}

#[test]
fn status_pixmaps() {
    let image = pixmap(vec![
        (32, 32, vec![0]),
        (1, 1, vec![128, 1, 2, 3]),
        (i32::MAX, 1, vec![]),
    ])
    .unwrap();
    assert_eq!(image.bgra, [3, 2, 1, 128]);
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Example(mpsc::Sender<(i32, i32)>);

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl Example {
        #[zbus(property)]
        fn id(&self) -> &str {
            "Example"
        }
        #[zbus(property)]
        fn icon_pixmap(&self) -> Pixmaps {
            vec![(1, 1, vec![255, 7, 8, 9])]
        }
        #[zbus(property)]
        fn menu(&self) -> zbus::zvariant::ObjectPath<'static> {
            zbus::zvariant::ObjectPath::try_from("/Menu").unwrap()
        }
        fn activate(&self, x: i32, y: i32) {
            self.0.send((x, y)).unwrap();
        }
    }

    struct Menu(mpsc::Sender<i32>);
    type Layout = (i32, Properties, Vec<OwnedValue>);
    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl Menu {
        fn about_to_show(&self, _id: i32) -> bool {
            false
        }
        fn get_layout(&self, _id: i32, _depth: i32, _properties: Vec<String>) -> (u32, Layout) {
            use zbus::zvariant::Value;
            let props = HashMap::from([("label", Value::from("_Show"))]);
            let child = Value::from((42i32, props, Vec::<Value>::new()));
            (1, (0, Properties::new(), vec![child.try_into().unwrap()]))
        }
        fn event(&self, id: i32, _action: &str, _value: OwnedValue, _time: u32) {
            self.0.send(id).unwrap();
        }
    }

    #[test]
    #[ignore = "run under dbus-run-session"]
    fn lifecycle() -> anyhow::Result<()> {
        let (tx, rx) = async_channel::unbounded();
        start(tx);
        let (activate, activated) = mpsc::channel();
        let (action, selected) = mpsc::channel();
        let c = zbus::blocking::connection::Builder::session()?
            .serve_at("/Example", Example(activate))?
            .serve_at("/Menu", Menu(action))?
            .build()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while c
            .call_method(
                Some(WATCHER),
                PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &("/Example",),
            )
            .is_err()
        {
            anyhow::ensure!(std::time::Instant::now() < deadline, "watcher unavailable");
            std::thread::sleep(Duration::from_millis(20));
        }
        let event = || -> anyhow::Result<ShellEvent> {
            loop {
                if let Ok(e) = rx.try_recv() {
                    return Ok(e);
                }
                anyhow::ensure!(std::time::Instant::now() < deadline, "missing tray event");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let ShellEvent::TrayUpserted(icon) = event()? else {
            anyhow::bail!("missing item")
        };
        assert_eq!(icon.icon.unwrap().bgra, [9, 8, 7, 255]);
        c.emit_signal(None::<&str>, "/Example", ITEM, "NewIcon", &())?;
        assert!(matches!(event()?,ShellEvent::TrayUpserted(i) if i.id==icon.id));
        click(icon.id, TrayClick::Primary, (10, 20));
        assert_eq!(activated.recv_timeout(Duration::from_secs(2))?, (10, 20));
        click(icon.id, TrayClick::Secondary, (10, 20));
        let ShellEvent::TrayMenu { items, .. } = event()? else {
            anyhow::bail!("missing menu")
        };
        assert_eq!(items[0].label, "Show");
        select(icon.id, 42);
        assert_eq!(selected.recv_timeout(Duration::from_secs(2))?, 42);
        drop(c);
        assert!(matches!(event()?,ShellEvent::TrayRemoved(id) if id==icon.id));
        Ok(())
    }
}
