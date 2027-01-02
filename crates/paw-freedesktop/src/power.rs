//! The battery, as UPower tells of it (its "display device": all batteries
//! as one).

use std::collections::HashMap;
use std::time::Duration;

use paw_core::power::{Battery, Warning};
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::OwnedValue;

const UPOWER: &str = "org.freedesktop.UPower";
const DEVICE: &str = "/org/freedesktop/UPower/devices/DisplayDevice";

/// What an object has in an interface, by name.
fn all(bus: &Connection, path: &str, interface: &str) -> zbus::Result<HashMap<String, OwnedValue>> {
    let properties = Some("org.freedesktop.DBus.Properties");
    bus.call_method(Some(UPOWER), path, properties, "GetAll", &(interface,))?
        .body()
        .deserialize()
}

fn battery(bus: &Connection) -> zbus::Result<Option<Battery>> {
    let device = all(bus, DEVICE, "org.freedesktop.UPower.Device")?;
    let daemon = all(bus, "/org/freedesktop/UPower", UPOWER)?;
    let used = get(&daemon, "OnBattery").unwrap_or(false);
    Ok(read(&device, !used))
}

fn get<T: TryFrom<OwnedValue>>(from: &HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    T::try_from(from.get(name)?.try_clone().ok()?).ok()
}

fn read(device: &HashMap<String, OwnedValue>, plugged: bool) -> Option<Battery> {
    const BATTERY: u32 = 2;
    const CHARGING: u32 = 1;
    const LOW: u32 = 3;
    const CRITICAL: u32 = 4;
    const ACTION: u32 = 5;
    if get::<u32>(device, "Type")? != BATTERY || !get(device, "IsPresent")? {
        return None;
    }
    let charging = get::<u32>(device, "State") == Some(CHARGING);
    let left: Option<i64> = get(
        device,
        if charging {
            "TimeToFull"
        } else {
            "TimeToEmpty"
        },
    );
    Some(Battery {
        level: (get::<f64>(device, "Percentage")? / 100.) as f32,
        plugged,
        charging,
        left: left
            .and_then(|s| u64::try_from(s).ok())
            .filter(|s| *s > 0)
            .map(Duration::from_secs),
        warning: match get::<u32>(device, "WarningLevel") {
            _ if plugged => None,
            Some(LOW) => Some(Warning::Low),
            Some(CRITICAL | ACTION) => Some(Warning::Critical),
            _ => None,
        },
    })
}

/// Does a desktop's power manager run? It warns of an empty battery itself.
pub fn manager_runs() -> bool {
    // Plasma, Xfce and MATE have the first name, GNOME the second.
    const MANAGERS: [&str; 2] = [
        "org.freedesktop.PowerManagement",
        "org.gnome.SettingsDaemon.Power",
    ];
    let bus = "org.freedesktop.DBus";
    Connection::session().is_ok_and(|session| {
        MANAGERS.iter().any(|name| {
            let path = "/org/freedesktop/DBus";
            let reply = session.call_method(Some(bus), path, Some(bus), "NameHasOwner", &(name,));
            reply.is_ok_and(|r| r.body().deserialize().unwrap_or(false))
        })
    })
}

/// Calls `changed` with the battery now and whenever it changes.
pub fn watch(changed: impl Fn(Option<Battery>) + Send + 'static) {
    let run = move || -> zbus::Result<()> {
        let bus = Connection::system()?;
        // Before the first look: nothing in between is missed.
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(UPOWER)?
            .interface("org.freedesktop.DBus.Properties")?
            .build();
        let changes = MessageIterator::for_match_rule(rule, &bus, None)?;
        let mut last = battery(&bus)?;
        changed(last.clone());
        for message in changes {
            message?;
            // Gone for a moment, as it restarts: the last is good enough.
            let Ok(now) = battery(&bus) else { continue };
            if now != last {
                last = now.clone();
                changed(now);
            }
        }
        Ok(())
    };
    let spawned = std::thread::Builder::new()
        .name("paw-battery".into())
        .spawn(move || {
            if let Err(err) = run() {
                log::info!("battery not followed: {err}");
            }
        });
    if let Err(err) = spawned {
        log::error!("battery thread: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn device(more: &[(&str, Value)]) -> HashMap<String, OwnedValue> {
        let common = [
            ("Type", Value::from(2u32)),
            ("IsPresent", Value::from(true)),
            ("Percentage", Value::from(72.4f64)),
        ];
        (common.iter().chain(more))
            .map(|(name, value)| (name.to_string(), value.try_to_owned().unwrap()))
            .collect()
    }

    #[test]
    fn reads_what_upower_says() {
        let used = device(&[
            ("State", Value::from(2u32)),
            ("TimeToEmpty", Value::from(11400i64)),
            ("WarningLevel", Value::from(1u32)),
        ]);
        let used = read(&used, false).unwrap();
        assert_eq!((used.percent(), used.warning), (72, None));
        assert_eq!(used.describe(), "3 h 10 min left");

        let charging = device(&[
            ("State", Value::from(1u32)),
            ("TimeToFull", Value::from(2400i64)),
            ("WarningLevel", Value::from(3u32)),
        ]);
        let charging = read(&charging, true).unwrap();
        assert_eq!(charging.describe(), "Charging, 40 min until full");
        assert_eq!(charging.warning, None);

        let action = read(&device(&[("WarningLevel", Value::from(5u32))]), false).unwrap();
        assert_eq!(action.warning, Some(Warning::Critical));

        assert_eq!(
            read(&device(&[("IsPresent", Value::from(false))]), true),
            None
        );
        assert_eq!(read(&HashMap::new(), true), None);
    }
}
