//! Who looks at the screen or acts for the user by other ways than the
//! display server's own, for the activity monitor (`paw_core::activity`):
//!
//! - the desktop portal: sharing and recording the screen, screenshots,
//!   remote control ([`sharer`]: for whom the portal's service takes them);
//! - the accessibility bus: reading what is in windows, pressing their
//!   buttons, entering text;
//! - input devices made by programs (uinput: `ydotool`), and programs that
//!   read the keyboard's device (Linux).
//!
//! A bus lets a user's program see what goes over it; only the calls asked
//! for come here.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use paw_core::activity::{Deed, Party, Report, Way, Whom, report};
use zbus::blocking::{Connection, MessageIterator, connection, fdo};

/// Calls that mean something: interface, member (none: any), what is done.
type Call = (&'static str, Option<&'static str>, Deed);

const PORTAL: &[Call] = &[
    (
        "org.freedesktop.portal.ScreenCast",
        Some("Start"),
        Deed::Look,
    ),
    (
        "org.freedesktop.portal.Screenshot",
        Some("Screenshot"),
        Deed::Look,
    ),
    (
        "org.freedesktop.portal.Screenshot",
        Some("PickColor"),
        Deed::Look,
    ),
    (
        "org.freedesktop.portal.RemoteDesktop",
        Some("NotifyKeyboardKeycode"),
        Deed::Type,
    ),
    (
        "org.freedesktop.portal.RemoteDesktop",
        Some("NotifyKeyboardKeysym"),
        Deed::Type,
    ),
    (
        "org.freedesktop.portal.RemoteDesktop",
        Some("NotifyPointerButton"),
        Deed::Click,
    ),
    (
        "org.freedesktop.portal.RemoteDesktop",
        Some("NotifyPointerMotionAbsolute"),
        Deed::Click,
    ),
    // Input goes on past the bus then.
    (
        "org.freedesktop.portal.RemoteDesktop",
        Some("Start"),
        Deed::Type,
    ),
    (
        "org.freedesktop.portal.InputCapture",
        Some("Enable"),
        Deed::Listen,
    ),
];

const ACCESSIBILITY: &[Call] = &[
    ("org.a11y.atspi.Text", Some("GetText"), Deed::Read),
    ("org.a11y.atspi.Accessible", Some("GetChildren"), Deed::Read),
    (
        "org.a11y.atspi.Accessible",
        Some("GetChildAtIndex"),
        Deed::Read,
    ),
    ("org.a11y.atspi.Cache", Some("GetItems"), Deed::Read),
    ("org.a11y.atspi.Action", Some("DoAction"), Deed::Click),
    ("org.a11y.atspi.EditableText", None, Deed::Type),
    (
        "org.a11y.atspi.DeviceEventController",
        Some("GenerateKeyboardEvent"),
        Deed::Type,
    ),
    (
        "org.a11y.atspi.DeviceEventController",
        Some("GenerateMouseEvent"),
        Deed::Click,
    ),
    (
        "org.a11y.atspi.DeviceEventController",
        Some("RegisterKeystrokeListener"),
        Deed::Listen,
    ),
];

/// Who asked the portal for the screen last.
static SHARER: Mutex<Option<Party>> = Mutex::new(None);

/// The app the portal's service takes pictures of the screen for.
pub fn sharer() -> Option<Party> {
    SHARER.lock().unwrap().clone()
}

/// Looks from now on, on threads of its own.
pub fn start() {
    let threads: [(&str, fn()); 3] = [
        ("paw-watch-portal", watch_portal),
        ("paw-watch-a11y", watch_accessibility),
        ("paw-watch-devices", watch_devices),
    ];
    for (name, run) in threads {
        if let Err(err) = std::thread::Builder::new().name(name.into()).spawn(run) {
            log::warn!("{name}: {err}");
        }
    }
}

fn watch_portal() {
    let ended = Connection::session()
        .map_err(anyhow::Error::from)
        .and_then(|monitor| follow(monitor, Connection::session()?, PORTAL, Way::Portal));
    if let Err(err) = ended {
        log::info!("who uses the desktop portal is not followed: {err:#}");
    }
}

/// The accessibility bus comes up with the first app that wants it.
fn watch_accessibility() {
    loop {
        if let Err(err) = accessibility() {
            log::debug!("the accessibility bus: {err:#}");
        }
        std::thread::sleep(Duration::from_secs(20));
    }
}

fn accessibility() -> anyhow::Result<()> {
    const NAME: &str = "org.a11y.Bus";
    let session = Connection::session()?;
    // Not started for our sake.
    if !fdo::DBusProxy::new(&session)?.name_has_owner(NAME.try_into()?)? {
        return Ok(());
    }
    let reply = session.call_method(Some(NAME), "/org/a11y/bus", Some(NAME), "GetAddress", &())?;
    let address: String = reply.body().deserialize()?;
    let connect = || connection::Builder::address(address.as_str())?.build();
    follow(connect()?, connect()?, ACCESSIBILITY, Way::Accessibility)
}

/// Follows calls on a bus: `monitor` only hears from then on, `ask` asks
/// whose they are.
fn follow(monitor: Connection, ask: Connection, calls: &[Call], way: Way) -> anyhow::Result<()> {
    let bus = fdo::DBusProxy::new(&ask)?;
    let mut rules = Vec::new();
    for (interface, member, _) in calls {
        let mut rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::MethodCall)
            .interface(*interface)?;
        if let Some(member) = member {
            rule = rule.member(*member)?;
        }
        rules.push(rule.build());
    }
    // Names are numbered and never given out again: what is known stays.
    let mut known: HashMap<String, Party> = HashMap::new();
    let mut party = |name: &str| -> Party {
        if let Some(party) = known.get(name) {
            return party.clone();
        }
        let pid = zbus::names::BusName::try_from(name)
            .ok()
            .and_then(|name| bus.get_connection_unix_process_id(name).ok());
        let party = pid.map(paw_x11::process::party).unwrap_or_default();
        if known.len() > 2000 {
            known.clear();
        }
        known.insert(name.to_string(), party.clone());
        party
    };
    let messages = MessageIterator::from(&monitor);
    fdo::MonitoringProxy::new(&monitor)?.become_monitor(&rules, 0)?;
    for message in messages {
        let message = message?;
        let header = message.header();
        let (Some(from), Some(interface), Some(member)) =
            (header.sender(), header.interface(), header.member())
        else {
            continue;
        };
        let call = (calls.iter())
            .find(|(i, m, _)| *i == interface.as_str() && m.is_none_or(|m| m == member.as_str()));
        let Some((_, _, deed)) = call else { continue };
        let who = party(from.as_str());
        // The service in between, about its own work.
        if who.name.starts_with("at-spi") || who.name.starts_with("xdg-desktop-portal") {
            continue;
        }
        let mut whom = Whom::Everything;
        if way == Way::Accessibility
            && let Some(to) = header.destination()
        {
            let to = party(to.as_str());
            if to.pid == who.pid {
                continue;
            }
            if !to.name.starts_with("at-spi") {
                whom = Whom::App {
                    pid: to.pid,
                    name: to.name,
                };
            }
        }
        if interface.as_str() == "org.freedesktop.portal.ScreenCast" {
            *SHARER.lock().unwrap() = Some(who.clone());
        }
        report(Report {
            who,
            deed: *deed,
            whom,
            way,
        });
    }
    anyhow::bail!("the bus is gone")
}

#[cfg(not(target_os = "linux"))]
fn watch_devices() {}

/// There is no notice of either: looked for now and then.
#[cfg(target_os = "linux")]
fn watch_devices() {
    let mut known: Vec<String> = Vec::new();
    loop {
        let now = devices::made_by_programs();
        for (id, name) in &now {
            if !known.contains(id) {
                let who = devices::holder(|path| path == "/dev/uinput").unwrap_or(Party {
                    name: name.clone(),
                    ..Party::default()
                });
                report(Report {
                    who,
                    deed: Deed::Type,
                    whom: Whom::Everything,
                    way: Way::Device,
                });
            }
        }
        known = now.into_iter().map(|(id, _)| id).collect();
        // Usually the user's programs may not open keyboards at all, and
        // there is nothing to look for.
        let keyboards = devices::open_keyboards();
        if !keyboards.is_empty()
            && let Some(who) = devices::holder(|path| keyboards.iter().any(|k| k == path))
        {
            report(Report {
                who,
                deed: Deed::Listen,
                whom: Whom::Everything,
                way: Way::Device,
            });
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(target_os = "linux")]
mod devices {
    use std::ffi::CString;

    use paw_core::activity::{Party, is_trusted};

    /// Input devices made through uinput: their number and name.
    pub fn made_by_programs() -> Vec<(String, String)> {
        let Ok(all) = std::fs::read_dir("/sys/devices/virtual/input") else {
            return Vec::new();
        };
        all.flatten()
            .filter_map(|entry| {
                let id = entry.file_name().to_string_lossy().into_owned();
                let name = std::fs::read_to_string(entry.path().join("name")).ok()?;
                let name = name.trim().to_string();
                // Headphones' buttons, made by BlueZ.
                let headphones = name.ends_with("(AVRCP)");
                (id.starts_with("input") && !headphones).then_some((id, name))
            })
            .collect()
    }

    /// Keyboards' devices the user's programs may read.
    pub fn open_keyboards() -> Vec<String> {
        let Ok(all) = std::fs::read_dir("/dev/input") else {
            return Vec::new();
        };
        all.flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with("event") {
                    return None;
                }
                let path = format!("/dev/input/{name}");
                let c_path = CString::new(path.as_str()).ok()?;
                // SAFETY: a plain call with a string of ours.
                let open = unsafe { libc::access(c_path.as_ptr(), libc::R_OK) } == 0;
                let keys = format!("/sys/class/input/{name}/device/capabilities/key");
                (open && has_letters(&std::fs::read_to_string(keys).ok()?)).then_some(path)
            })
            .collect()
    }

    /// Whether a device's key bits (words, the lowest last) have letters.
    pub fn has_letters(bits: &str) -> bool {
        const KEY_A: u32 = 30;
        let lowest = bits.split_whitespace().next_back();
        let lowest = lowest.and_then(|w| u64::from_str_radix(w, 16).ok());
        lowest.is_some_and(|w| w & 1 << KEY_A != 0)
    }

    /// A program, of those the user may look into, that has a file open.
    pub fn holder(is_it: impl Fn(&str) -> bool) -> Option<Party> {
        for process in std::fs::read_dir("/proc").ok()?.flatten() {
            let Ok(pid) = process.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(files) = std::fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            let has = files.flatten().any(|file| {
                std::fs::read_link(file.path()).is_ok_and(|to| to.to_str().is_some_and(&is_it))
            });
            if has {
                let who = paw_x11::process::party(pid);
                if !is_trusted(&who) {
                    return Some(who);
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_keyboard_has_letters() {
            assert!(super::has_letters(
                "402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe\n"
            ));
            assert!(!super::has_letters("10000000000000 0\n"));
        }
    }
}
