//! The default sound output through `pactl`, which speaks to PulseAudio
//! and to PipeWire's PulseAudio server alike.

use paw_core::{AudioOutput, AudioState};

pub fn state() -> Option<AudioState> {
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
    let percent = format!("{}%", (volume.clamp(0.0, 1.0) * 100.0).round() as u32);
    pactl(&["set-sink-volume", "@DEFAULT_SINK@", &percent])
}

pub fn set_muted(muted: bool) -> anyhow::Result<()> {
    pactl(&[
        "set-sink-mute",
        "@DEFAULT_SINK@",
        if muted { "1" } else { "0" },
    ])
}

pub fn set_default_output(id: &str) -> anyhow::Result<()> {
    pactl(&["set-default-sink", id])
}
