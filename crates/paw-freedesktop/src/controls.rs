//! Control Center's radios, network and media: NetworkManager (`nmcli`),
//! the kernel's radio switches (`rfkill`), and media players through MPRIS
//! (`org.mpris.MediaPlayer2.*` on the session bus). Without NetworkManager
//! (FreeBSD as installed, where rc.conf and wpa_supplicant configure the
//! network) the interfaces are read from `ifconfig`.

use paw_core::{ControlsState, MediaCommand, NowPlaying, RadioKind};

pub fn state() -> ControlsState {
    let (wifi, network) = if crate::on_path("nmcli") {
        network_manager()
    } else {
        ifconfig()
    };
    ControlsState {
        wifi,
        bluetooth: bluetooth(),
        network,
        now_playing: now_playing(),
    }
}

/// The Wi-Fi radio and the network in use, from NetworkManager.
fn network_manager() -> (Option<bool>, Option<String>) {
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
    (wifi, network)
}

/// One interface as `ifconfig` shows it.
#[derive(Debug, Default, PartialEq)]
struct Interface {
    name: String,
    up: bool,
    /// In the `wlan` group: a FreeBSD Wi-Fi interface (wlan(4)).
    wireless: bool,
    ethernet: bool,
    /// `status: active` (wired) or `associated` (Wi-Fi).
    connected: bool,
    ssid: Option<String>,
}

/// The Wi-Fi interfaces (up or down) and the network in use, from
/// ifconfig(8). Wi-Fi first, then a wired link.
fn ifconfig() -> (Option<bool>, Option<String>) {
    let interfaces = parse_ifconfig(&crate::output("ifconfig", &[]).unwrap_or_default());
    let wireless: Vec<&Interface> = interfaces.iter().filter(|i| i.wireless).collect();
    let wifi = (!wireless.is_empty()).then(|| wireless.iter().any(|i| i.up));
    let network = wireless
        .iter()
        .find(|i| i.up && i.connected)
        .map(|i| i.ssid.clone().unwrap_or_else(|| "Wi‑Fi".into()))
        .or_else(|| {
            interfaces
                .iter()
                .any(|i| i.ethernet && i.up && i.connected)
                .then(|| "Ethernet".into())
        });
    (wifi, network)
}

fn parse_ifconfig(text: &str) -> Vec<Interface> {
    let mut interfaces: Vec<Interface> = Vec::new();
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            // "em0: flags=1008843<UP,BROADCAST,...> metric 0 mtu 1500"
            let Some((name, rest)) = line.split_once(": ") else {
                continue;
            };
            let flags = rest
                .split_once('<')
                .and_then(|(_, f)| f.split_once('>'))
                .map(|(f, _)| f)
                .unwrap_or_default();
            interfaces.push(Interface {
                name: name.to_string(),
                up: flags.split(',').any(|f| f == "UP"),
                ..Default::default()
            });
            continue;
        }
        let Some(interface) = interfaces.last_mut() else {
            continue;
        };
        let line = line.trim();
        if let Some(status) = line.strip_prefix("status: ") {
            interface.connected = matches!(status, "active" | "associated");
        } else if let Some(media) = line.strip_prefix("media: ") {
            // Wi-Fi says "IEEE 802.11 Wireless Ethernet ...".
            interface.ethernet = media.starts_with("Ethernet");
        } else if let Some(groups) = line.strip_prefix("groups: ") {
            interface.wireless = groups.split_whitespace().any(|g| g == "wlan");
        } else if let Some(ssid) = line.strip_prefix("ssid ") {
            // `ssid "Cafe Free" channel 6 ...`: quoted when it has spaces.
            let ssid = match ssid.strip_prefix('"') {
                Some(quoted) => quoted.split('"').next().unwrap_or_default(),
                None => ssid.split_whitespace().next().unwrap_or_default(),
            };
            interface.ssid = (!ssid.is_empty()).then(|| ssid.to_string());
        }
    }
    interfaces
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
    if kind == RadioKind::WiFi && !crate::on_path("nmcli") {
        return set_wlan(on);
    }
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

/// Brings the wlan(4) interfaces up or down. ifconfig(8) needs root for
/// that, as configuring the network does on FreeBSD; for other users this
/// fails, and the tile shows the state as it stays.
fn set_wlan(on: bool) -> anyhow::Result<()> {
    let interfaces = parse_ifconfig(&crate::output("ifconfig", &[]).unwrap_or_default());
    let mut wireless = interfaces.iter().filter(|i| i.wireless).peekable();
    anyhow::ensure!(wireless.peek().is_some(), "no Wi-Fi interface");
    for interface in wireless {
        let state = if on { "up" } else { "down" };
        let status = std::process::Command::new("ifconfig")
            .args([interface.name.as_str(), state])
            .status()?;
        anyhow::ensure!(
            status.success(),
            "ifconfig {} {state}: {status} (needs root)",
            interface.name
        );
    }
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

pub fn now_playing() -> Option<NowPlaying> {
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
        MediaCommand::Play => "Play",
        MediaCommand::Pause => "Pause",
        MediaCommand::Stop => "Stop",
        MediaCommand::FastForward | MediaCommand::Rewind => {
            // Microseconds.
            let by: i64 = if command == MediaCommand::Rewind {
                -10_000_000
            } else {
                10_000_000
            };
            proxy.call_method("Seek", &(by,))?;
            return Ok(());
        }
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

    #[test]
    fn ifconfig_interfaces() {
        let text = "\
em0: flags=1008843<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST,LOWER_UP> metric 0 mtu 1500
\toptions=4e504bb<RXCSUM,TXCSUM,VLAN_MTU>
\tether 08:00:27:aa:bb:cc
\tmedia: Ethernet autoselect (1000baseT <full-duplex>)
\tstatus: active
\tnd6 options=23<PERFORMNUD,ACCEPT_RTADV,AUTO_LINKLOCAL>
lo0: flags=1008049<UP,LOOPBACK,RUNNING,MULTICAST,LOWER_UP> metric 0 mtu 16384
\tgroups: lo
wlan0: flags=8843<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> metric 0 mtu 1500
\tssid \"Cafe Free\" channel 6 (2437 MHz 11g ht/20) bssid 00:11:22:33:44:55
\tmedia: IEEE 802.11 Wireless Ethernet MCS mode 11ng
\tstatus: associated
\tgroups: wlan
";
        let interfaces = super::parse_ifconfig(text);
        assert_eq!(interfaces.len(), 3);
        assert!(interfaces[0].ethernet && interfaces[0].up && interfaces[0].connected);
        assert!(!interfaces[1].ethernet && !interfaces[1].wireless);
        let wlan = &interfaces[2];
        assert!(wlan.wireless && wlan.up && wlan.connected && !wlan.ethernet);
        assert_eq!(wlan.ssid.as_deref(), Some("Cafe Free"));
    }
}
