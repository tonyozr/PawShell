//! The default sound output through `pactl`, which speaks to PulseAudio
//! and to PipeWire's PulseAudio server alike. Without either (FreeBSD as
//! installed), the kernel's OSS devices: the cards from `/dev/sndstat`,
//! volume and mute through mixer(8).

use paw_core::{AudioOutput, AudioState};

/// Whether sound goes through a PulseAudio server: `pactl` is there and
/// one answers (pactl starts one where it may).
fn pulse() -> bool {
    crate::on_path("pactl") && crate::output("pactl", &["get-default-sink"]).is_some()
}

pub fn state() -> Option<AudioState> {
    if pulse() {
        pulse_state()
    } else if cfg!(target_os = "freebsd") {
        oss::state()
    } else {
        None
    }
}

fn pulse_state() -> Option<AudioState> {
    let default = crate::output("pactl", &["get-default-sink"])?;
    let sinks: serde_json::Value =
        serde_json::from_str(&crate::output("pactl", &["-f", "json", "list", "sinks"])?).ok()?;
    let sinks = sinks.as_array()?;
    let mut state = AudioState::default();
    for sink in sinks {
        let name = sink["name"].as_str().unwrap_or_default().to_string();
        let is_default = name == default;
        if is_default {
            state.muted = sink["mute"].as_bool().unwrap_or(false);
            // The loudest channel, as "value_percent": "40%".
            state.volume = sink["volume"]
                .as_object()
                .into_iter()
                .flat_map(|channels| channels.values())
                .filter_map(|c| c["value_percent"].as_str())
                .filter_map(|p| p.trim_end_matches('%').trim().parse::<f32>().ok())
                .fold(0.0, f32::max)
                / 100.0;
        }
        state.outputs.push(AudioOutput {
            name: sink["description"]
                .as_str()
                .filter(|d| !d.is_empty())
                .unwrap_or(&name)
                .to_string(),
            id: name,
            default: is_default,
        });
    }
    Some(state)
}

fn pactl(args: &[&str]) -> anyhow::Result<()> {
    let status = std::process::Command::new("pactl").args(args).status()?;
    anyhow::ensure!(status.success(), "pactl {}: {status}", args.join(" "));
    Ok(())
}

pub fn set_volume(volume: f32) -> anyhow::Result<()> {
    if !pulse() && cfg!(target_os = "freebsd") {
        return oss::set_volume(volume);
    }
    let percent = format!("{}%", (volume.clamp(0.0, 1.0) * 100.0).round() as u32);
    pactl(&["set-sink-volume", "@DEFAULT_SINK@", &percent])
}

pub fn set_muted(muted: bool) -> anyhow::Result<()> {
    if !pulse() && cfg!(target_os = "freebsd") {
        return oss::set_muted(muted);
    }
    pactl(&[
        "set-sink-mute",
        "@DEFAULT_SINK@",
        if muted { "1" } else { "0" },
    ])
}

pub fn set_default_output(id: &str) -> anyhow::Result<()> {
    if !pulse() && cfg!(target_os = "freebsd") {
        return oss::set_default_output(id);
    }
    pactl(&["set-default-sink", id])
}

/// FreeBSD's sound(4): the default card's master volume (`vol`) through
/// mixer(8), which FreeBSD 14 and later understand as `vol.volume=0.75`.
mod oss {
    use paw_core::{AudioOutput, AudioState};

    fn mixer(args: &[&str]) -> anyhow::Result<()> {
        let status = std::process::Command::new("mixer").args(args).status()?;
        anyhow::ensure!(status.success(), "mixer {}: {status}", args.join(" "));
        Ok(())
    }

    pub fn state() -> Option<AudioState> {
        let sndstat = std::fs::read_to_string("/dev/sndstat").ok()?;
        let mut state = AudioState {
            outputs: outputs(&sndstat),
            ..Default::default()
        };
        if state.outputs.is_empty() {
            return None;
        }
        let (volume, muted) = volume(&crate::output("mixer", &["-o"]).unwrap_or_default());
        state.volume = volume;
        state.muted = muted;
        Some(state)
    }

    /// The cards that play, from `/dev/sndstat`:
    /// `pcm0: <Realtek ALC892 (Analog)> (play/rec) default`.
    pub(super) fn outputs(sndstat: &str) -> Vec<AudioOutput> {
        sndstat
            .lines()
            .filter_map(|line| {
                let (id, rest) = line.split_once(": <")?;
                if !id.starts_with("pcm") || id.contains(char::is_whitespace) {
                    return None;
                }
                let (name, rest) = rest.split_once('>')?;
                rest.contains("play").then(|| AudioOutput {
                    name: name.to_string(),
                    id: id.to_string(),
                    default: rest.split_whitespace().any(|w| w == "default"),
                })
            })
            .collect()
    }

    /// The master volume (its louder side) and mute, from `mixer -o`:
    /// `vol.volume=0.75:0.75`, `vol.mute=off`.
    pub(super) fn volume(text: &str) -> (f32, bool) {
        let mut volume = 0.0;
        let mut muted = false;
        for line in text.lines() {
            if let Some(levels) = line.strip_prefix("vol.volume=") {
                volume = levels
                    .split(':')
                    .filter_map(|l| l.trim().parse::<f32>().ok())
                    .fold(0.0, f32::max);
            } else if let Some(mute) = line.strip_prefix("vol.mute=") {
                muted = matches!(mute.trim(), "on" | "1");
            }
        }
        (volume, muted)
    }

    pub fn set_volume(volume: f32) -> anyhow::Result<()> {
        mixer(&[&format!("vol.volume={:.2}", volume.clamp(0.0, 1.0))])
    }

    pub fn set_muted(muted: bool) -> anyhow::Result<()> {
        mixer(&[if muted { "vol.mute=on" } else { "vol.mute=off" }])
    }

    /// `mixer -d pcmN` changes `hw.snd.default_unit`, which only root may:
    /// for other users this fails (sysctl.conf sets it for good).
    pub fn set_default_output(id: &str) -> anyhow::Result<()> {
        mixer(&["-d", id])
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn oss_outputs_and_volume() {
        let sndstat = "\
Installed devices:
pcm0: <Realtek ALC892 (Analog)> (play/rec) default
pcm1: <Realtek ALC892 (Rear Digital)> (play)
pcm2: <USB audio> (rec)
No devices installed from userspace.
";
        let outputs = super::oss::outputs(sndstat);
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].id, "pcm0");
        assert_eq!(outputs[0].name, "Realtek ALC892 (Analog)");
        assert!(outputs[0].default && !outputs[1].default);
        let (volume, muted) = super::oss::volume("vol.volume=0.50:0.75\nvol.mute=on\n");
        assert_eq!(volume, 0.75);
        assert!(muted);
    }
}
