//! Control Center's radios, network and media: NetworkManager (`nmcli`),
//! the kernel's radio switches (`rfkill`), and media players through MPRIS
//! (`org.mpris.MediaPlayer2.*` on the session bus).

use paw_core::{ControlsState, MediaCommand, NowPlaying, RadioKind};

pub fn state() -> ControlsState {
    let devices = crate::output("nmcli", &["-t", "-f", "TYPE,STATE,CONNECTION", "device"]);
    let devices: Vec<Vec<String>> = devices
        .as_deref()
        .unwrap_or_default()
        .lines()
        .map(split_nmcli)
        .collect();
    let has_wifi = devices.iter().any(|d| d[0] == "wifi");
    let wifi = has_wifi
        .then(|| crate::output("nmcli", &["radio", "wifi"]))
        .flatten()
        .map(|s| s == "enabled");
    // The connected device that is not the loopback, Wi-Fi first.
    let network = devices
        .iter()
        .filter(|d| d.len() >= 3 && d[1] == "connected")
        .find_map(|d| match d[0].as_str() {
            "wifi" => Some(d[2].clone()),
            _ => None,
        })
        .or_else(|| {
            devices
                .iter()
                .filter(|d| d.len() >= 3 && d[1] == "connected")
                .find_map(|d| match d[0].as_str() {
                    "ethernet" => Some("Ethernet".to_string()),
                    "gsm" | "cdma" => Some("Mobile".to_string()),
                    "vpn" | "wireguard" | "loopback" | "bridge" | "tun" => None,
                    _ => Some(d[2].clone()),
                })
        });
    ControlsState {
        wifi,
        bluetooth: bluetooth(),
        network,
        now_playing: now_playing(),
    }
}

/// `nmcli -t` fields: `:` separated, `\:` inside a value.
fn split_nmcli(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    fields.last_mut().unwrap().push(next);
                }
            }
            ':' => fields.push(String::new()),
            c => fields.last_mut().unwrap().push(c),
        }
    }
    while fields.len() < 3 {
        fields.push(String::new());
    }
    fields
}

/// On when any Bluetooth radio is unblocked; `None` without one.
fn bluetooth() -> Option<bool> {
    let list = crate::output("rfkill", &["-n", "-o", "TYPE,SOFT,HARD"])?;
    let radios: Vec<bool> = list
        .lines()
        .filter_map(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            (words.first() == Some(&"bluetooth"))
                .then(|| words.get(1) == Some(&"unblocked") && words.get(2) == Some(&"unblocked"))
        })
        .collect();
    (!radios.is_empty()).then(|| radios.iter().any(|&on| on))
}

pub fn set_radio(kind: RadioKind, on: bool) -> anyhow::Result<()> {
    let (program, args): (&str, Vec<&str>) = match kind {
        RadioKind::WiFi => (
            "nmcli",
            vec!["radio", "wifi", if on { "on" } else { "off" }],
        ),
        RadioKind::Bluetooth => (
            "rfkill",
            vec![if on { "unblock" } else { "block" }, "bluetooth"],
        ),
    };
    let status = std::process::Command::new(program).args(&args).status()?;
    anyhow::ensure!(status.success(), "{program} {}: {status}", args.join(" "));
    Ok(())
}

// ----- MPRIS -----------------------------------------------------------------

const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

fn session() -> Option<zbus::blocking::Connection> {
    // One connection for the shell's life: these are polled.
    static CONNECTION: std::sync::OnceLock<Option<zbus::blocking::Connection>> =
        std::sync::OnceLock::new();
    CONNECTION
        .get_or_init(|| zbus::blocking::Connection::session().ok())
        .clone()
}

/// The players on the bus, the playing one first.
fn players(conn: &zbus::blocking::Connection) -> Vec<(String, bool)> {
    let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) else {
        return Vec::new();
    };
    let Ok(names) = dbus.list_names() else {
        return Vec::new();
    };
    let mut players: Vec<(String, bool)> = names
        .into_iter()
        .map(|n| n.to_string())
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .map(|name| {
            let playing = property::<String>(conn, &name, PLAYER, "PlaybackStatus")
                .is_some_and(|s| s == "Playing");
            (name, playing)
        })
        .collect();
    players.sort_by_key(|(_, playing)| !playing);
    players
}

fn property<T>(conn: &zbus::blocking::Connection, name: &str, iface: &str, prop: &str) -> Option<T>
where
    T: TryFrom<zbus::zvariant::OwnedValue>,
{
    let proxy = zbus::blocking::Proxy::new(conn, name, "/org/mpris/MediaPlayer2", iface).ok()?;
    let value: zbus::zvariant::OwnedValue = proxy.get_property(prop).ok()?;
    T::try_from(value).ok()
}

fn now_playing() -> Option<NowPlaying> {
    use zbus::zvariant::{OwnedValue, Value};
    let conn = session()?;
    let (name, playing) = players(&conn).into_iter().next()?;
    let metadata: std::collections::HashMap<String, OwnedValue> =
        property(&conn, &name, PLAYER, "Metadata")?;
    let text = |key: &str| match metadata.get(key).map(|v| &**v) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => String::new(),
    };
    let title = text("xesam:title");
    if title.is_empty() {
        return None;
    }
    let app = property::<String>(&conn, &name, "org.mpris.MediaPlayer2", "Identity")
        .unwrap_or_else(|| {
            name.trim_start_matches("org.mpris.MediaPlayer2.")
                .to_string()
        });
    Some(NowPlaying {
        title,
        artist: text("xesam:artist"),
        app,
        playing,
    })
}

pub fn media(command: MediaCommand) -> anyhow::Result<()> {
    let conn = session().ok_or_else(|| anyhow::anyhow!("no session bus"))?;
    let (name, _) = players(&conn)
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("no media player"))?;
    let proxy = zbus::blocking::Proxy::new(&conn, name, "/org/mpris/MediaPlayer2", PLAYER)?;
    let method = match command {
        MediaCommand::PlayPause => "PlayPause",
        MediaCommand::Next => "Next",
        MediaCommand::Previous => "Previous",
    };
    proxy.call_method(method, &())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn nmcli_fields() {
        assert_eq!(
            super::split_nmcli(r"wifi:connected:Cafe\: Free"),
            vec!["wifi", "connected", "Cafe: Free"]
        );
    }
}
