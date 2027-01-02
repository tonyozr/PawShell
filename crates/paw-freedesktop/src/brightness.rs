//! How bright a laptop's own display is: read from the kernel's backlight,
//! set through logind, which lets the active user do it.

use std::path::{Path, PathBuf};

use anyhow::Context as _;

/// The backlight to go by: the kernel's advice is firmware first, then
/// platform, then raw.
fn backlight(all: &Path) -> Option<PathBuf> {
    let found = std::fs::read_dir(all).ok()?.flatten().map(|e| e.path());
    found.min_by_key(|path| {
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        let order = ["firmware", "platform", "raw"];
        order.iter().position(|k| *k == kind.trim()).unwrap_or(3)
    })
}

fn number(path: PathBuf) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read(light: &Path) -> Option<f32> {
    let now = number(light.join("brightness"))?;
    let max = number(light.join("max_brightness")).filter(|max| *max > 0)?;
    Some((now as f32 / max as f32).min(1.))
}

/// 0.0 – 1.0; `None` without a display that has it.
pub fn get() -> Option<f32> {
    read(&backlight(Path::new("/sys/class/backlight"))?)
}

pub fn set(level: f32) -> anyhow::Result<()> {
    let light = backlight(Path::new("/sys/class/backlight")).context("no backlight")?;
    let max = number(light.join("max_brightness")).context("max_brightness")?;
    // Never quite off: nothing would be seen of the way back.
    let value = ((level.clamp(0., 1.) * max as f32).round() as u32).max(1);
    let name = light.file_name().unwrap_or_default().to_string_lossy();
    let asked = zbus::blocking::Connection::system().and_then(|bus| {
        bus.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &("backlight", name.as_ref(), value),
        )
    });
    match asked {
        Ok(_) => Ok(()),
        // Without logind: where udev rules let the user write it.
        Err(err) => std::fs::write(light.join("brightness"), value.to_string())
            .with_context(|| format!("logind: {err}; writing the backlight")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_before_raw() {
        let all = std::env::temp_dir().join(format!("paw-backlight-{}", std::process::id()));
        for (name, kind, now) in [("intel", "raw", "10"), ("acpi", "firmware", "5")] {
            let dir = all.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for (file, text) in [
                ("type", kind),
                ("brightness", now),
                ("max_brightness", "20"),
            ] {
                std::fs::write(dir.join(file), format!("{text}\n")).unwrap();
            }
        }
        let light = backlight(&all).unwrap();
        assert!(light.ends_with("acpi"));
        assert_eq!(read(&light), Some(0.25));
        std::fs::remove_dir_all(&all).unwrap();
        assert_eq!(backlight(&all), None);
    }
}
