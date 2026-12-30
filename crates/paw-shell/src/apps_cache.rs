//! The Apps window's list and icons as they were last read, on disk: after
//! a restart they are there at once, while the system is asked again (which
//! takes seconds). Only a copy: without it everything is read anew.
//! Slow, not for the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use paw_core::IconData;
use paw_core::catalog::Installed;

/// Named after its format: one of another version is not found.
const LIST: &str = "list-1.json";

fn folder() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("PawShell").join("apps"))
}

pub fn load() -> Option<Installed> {
    load_from(&folder()?)
}

/// Keeps the list, and only the icons of the apps in it.
pub fn save(installed: &Installed) {
    let saved = folder().map(|dir| save_to(&dir, installed));
    if let Some(Err(err)) = saved {
        log::warn!("keeping the list of apps: {err:#}");
    }
}

pub fn icon(target: &Path) -> Option<IconData> {
    icon_in(&folder()?, target)
}

/// Keeps an icon; false when it is the one already kept.
pub fn save_icon(target: &Path, icon: &IconData) -> bool {
    folder().is_none_or(|dir| save_icon_to(&dir, target, icon))
}

fn load_from(dir: &Path) -> Option<Installed> {
    serde_json::from_slice(&std::fs::read(dir.join(LIST)).ok()?).ok()
}

fn save_to(dir: &Path, installed: &Installed) -> anyhow::Result<()> {
    write(&dir.join(LIST), &serde_json::to_vec(installed)?)?;
    let kept: HashSet<PathBuf> = (installed.apps.iter())
        .map(|app| icon_path(dir, &app.target))
        .collect();
    for file in std::fs::read_dir(dir)?.flatten() {
        let path = file.path();
        if path.extension().is_some_and(|e| e == "png") && !kept.contains(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

fn icon_in(dir: &Path, target: &Path) -> Option<IconData> {
    let picture = image::open(icon_path(dir, target)).ok()?.into_rgba8();
    let (width, height) = picture.dimensions();
    Some(IconData {
        width,
        height,
        bgra: swap_red_and_blue(picture.into_raw()),
    })
}

fn save_icon_to(dir: &Path, target: &Path, icon: &IconData) -> bool {
    let mut png = std::io::Cursor::new(Vec::new());
    let encoded = image::write_buffer_with_format(
        &mut png,
        &swap_red_and_blue(icon.bgra.clone()),
        icon.width,
        icon.height,
        image::ExtendedColorType::Rgba8,
        image::ImageFormat::Png,
    );
    let path = icon_path(dir, target);
    if encoded.is_err() {
        return true;
    }
    if std::fs::read(&path).is_ok_and(|old| old == *png.get_ref()) {
        return false;
    }
    if let Err(err) = write(&path, png.get_ref()) {
        log::debug!("keeping an icon: {err:#}");
    }
    true
}

fn icon_path(dir: &Path, target: &Path) -> PathBuf {
    // FNV-1a: the same in every build, unlike the standard hasher.
    let hash = (target.to_string_lossy().bytes()).fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    dir.join(format!("{hash:016x}.png"))
}

/// Whole or not at all: the shell may be ended at any time.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(part, path)
}

fn swap_red_and_blue(mut pixels: Vec<u8>) -> Vec<u8> {
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use paw_core::AppEntry;
    use paw_core::catalog::Category;

    #[test]
    fn keeps_apps_and_icons() {
        let dir = std::env::temp_dir().join(format!("pawshell-apps-{}", std::process::id()));
        let target = PathBuf::from(r"shell:AppsFolder\Some.App!App");
        assert!(load_from(&dir).is_none());

        let mut installed = Installed::default();
        installed.apps.push(AppEntry {
            name: "Some App".into(),
            target: target.clone(),
            children: Vec::new(),
        });
        installed.usage.insert(target.clone(), 1.5);
        (installed.categories).insert(target.clone(), Category::Media);
        let icon = IconData {
            width: 2,
            height: 1,
            bgra: vec![1, 2, 3, 255, 40, 50, 60, 70],
        };
        assert!(save_icon_to(&dir, &target, &icon));
        assert!(!save_icon_to(&dir, &target, &icon));
        assert!(save_icon_to(&dir, Path::new("gone"), &icon));
        save_to(&dir, &installed).unwrap();

        let loaded = load_from(&dir).unwrap();
        assert_eq!(loaded.apps[0].target, target);
        assert_eq!(loaded.usage, installed.usage);
        assert_eq!(loaded.categories, installed.categories);
        assert_eq!(icon_in(&dir, &target).unwrap().bgra, icon.bgra);
        // Not in the list any more.
        assert!(icon_in(&dir, Path::new("gone")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
