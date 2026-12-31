//! Incoming native drops. A shell icon being rearranged has a distinct
//! drag type and never reaches this handler.
use super::{names, platform};
use gpui::{App, AppContext as _, ExternalPaths};
use std::path::{Path, PathBuf};

fn move_paths(paths: &[PathBuf], dest: &Path, arrived: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if !dest.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    let mut skipped = Vec::new();
    for path in paths {
        let Some(name) = path.file_name() else {
            continue;
        };
        if !path.is_absolute() || path.parent() == Some(dest) {
            continue;
        }
        let target = dest.join(name);
        if dest.starts_with(path) || target.symlink_metadata().is_ok() {
            skipped.push(name.to_string_lossy().into_owned());
            continue;
        }
        // Try a single no-replace rename first. Let the platform file
        // manager handle cross-device transfers and progress dialogs.
        if let Err(err) = names::rename(path, &target) {
            if target.symlink_metadata().is_ok() || err.kind() == std::io::ErrorKind::AlreadyExists
            {
                skipped.push(name.to_string_lossy().into_owned());
                continue;
            }
            platform::move_files_now(vec![path.clone()], dest.to_owned());
            if target.symlink_metadata().is_err() {
                skipped.push(name.to_string_lossy().into_owned());
                continue;
            }
        }
        arrived.push(target);
    }
    if skipped.is_empty() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "Skipped {}",
            skipped.join(", ")
        )))
    }
}

pub fn receive(paths: &ExternalPaths, folder: Option<PathBuf>, cx: &mut App) {
    receive_at(paths, folder, Vec::new(), cx)
}

pub(super) fn receive_at(
    paths: &ExternalPaths,
    folder: Option<PathBuf>,
    cells: Vec<[u32; 2]>,
    cx: &mut App,
) {
    cx.stop_propagation();
    let paths = paths.paths().to_vec();
    if paths.is_empty() {
        return;
    }
    cx.spawn(async move |cx| {
        let result = cx
            .background_spawn(async move {
                let dest = match folder {
                    Some(folder) => folder,
                    None => {
                        let dir = dirs::desktop_dir()
                            .or_else(|| dirs::home_dir().map(|h| h.join("Desktop")))
                            .ok_or_else(|| std::io::Error::other("Desktop folder unavailable"))?;
                        std::fs::create_dir_all(&dir)?;
                        dir
                    }
                };
                let mut arrived = Vec::new();
                let result = move_paths(&paths, &dest, &mut arrived);
                Ok::<_, std::io::Error>((arrived, result))
            })
            .await;
        cx.update(|cx| {
            let (arrived, result) = result.unwrap_or_else(|e| (Vec::new(), Err(e)));
            let files = cx.global_mut::<super::Files>();
            for (path, cell) in arrived.into_iter().zip(cells) {
                files
                    .arrivals
                    .insert(path, (cell, std::time::Instant::now()));
            }
            cx.refresh_windows();
            names::refresh(cx);
            if let Err(err) = result {
                crate::notify::show(
                    paw_core::Notification {
                        buttons: Vec::new(),
                        app: "Desktop Files".into(),
                        title: "Could not move all items".into(),
                        body: err.to_string(),
                        icon: None,
                        target: paw_core::NotificationTarget::None,
                    },
                    cx,
                );
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    #[test]
    fn external_drop_moves_and_preserves_existing_items() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!(
            "paw-drop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dest = dir.join("dest");
        fs::create_dir_all(&dest).unwrap();
        let file = dir.join("report.txt");
        let folder = dir.join("folder");
        let conflict = dir.join("taken.txt");
        fs::create_dir(&folder).unwrap();
        fs::write(&file, b"report").unwrap();
        fs::write(&conflict, b"keep").unwrap();
        fs::write(dest.join("taken.txt"), b"existing").unwrap();
        assert!(
            super::move_paths(
                &[file.clone(), folder.clone(), conflict.clone()],
                &dest,
                &mut Vec::new()
            )
            .is_err()
        );
        assert!(!file.exists() && !folder.exists());
        assert_eq!(fs::read(dest.join("report.txt")).unwrap(), b"report");
        assert_eq!(fs::read(dest.join("taken.txt")).unwrap(), b"existing");
        assert_eq!(fs::read(&conflict).unwrap(), b"keep");
        assert!(super::move_paths(&[dest.join("report.txt")], &dest, &mut Vec::new()).is_ok());
        fs::remove_file(dest.join("report.txt")).unwrap();
        fs::remove_file(dest.join("taken.txt")).unwrap();
        fs::remove_file(conflict).unwrap();
        fs::remove_dir(dest.join("folder")).unwrap();
        fs::remove_dir(dest).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
