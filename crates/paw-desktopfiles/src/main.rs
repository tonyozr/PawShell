//! Publish desktop items as unmapped X11 windows. The compositor uses their
//! UTF-8 titles and EWMH icons, so they never acquire taskbar entries or focus.
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use x11rb::{connection::Connection, protocol::xproto::*, wrapper::ConnectionExt as _};

#[derive(PartialEq, Eq, Debug)]
struct Item {
    path: PathBuf,
    kind: &'static str,
    modified: Option<SystemTime>,
    hidden: bool,
}

#[cfg(windows)]
fn drives() -> Vec<Item> {
    use windows::{
        Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives},
        core::PCWSTR,
    };
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let root = format!("{}:\\", (b'A' + i) as char);
            let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
            let kind = match unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) } {
                2 => "external",
                4 => "network",
                5 => "optical",
                _ => "local",
            };
            Item {
                path: root.into(),
                kind,
                modified: None,
                hidden: false,
            }
        })
        .collect()
}

#[cfg(unix)]
fn drives() -> Vec<Item> {
    let mut list = vec![Item {
        path: "/".into(),
        kind: "local",
        modified: None,
        hidden: false,
    }];
    #[cfg(target_os = "linux")]
    let mounts = std::fs::read_to_string("/proc/self/mounts").ok();
    #[cfg(not(target_os = "linux"))]
    let mounts = std::process::Command::new("mount")
        .arg("-p")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    if let Some(mounts) = mounts {
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let (Some(dev), Some(dir), Some(fs)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let path = PathBuf::from(dir.replace("\\040", " ").replace("\\134", "\\"));
            if path == Path::new("/") {
                continue;
            }
            let kind = match fs {
                "iso9660" | "cd9660" | "udf" => "optical",
                "nfs" | "nfs4" | "cifs" | "smbfs" | "fuse.sshfs" => "network",
                _ if ["/media", "/run/media", "/mnt"]
                    .iter()
                    .any(|d| path.starts_with(d)) =>
                {
                    "external"
                }
                _ if dev.starts_with("/dev/")
                    && !path.starts_with("/boot")
                    && !path.starts_with("/proc") =>
                {
                    "local"
                }
                _ => continue,
            };
            list.push(Item {
                path,
                kind,
                modified: None,
                hidden: false,
            });
        }
    }
    list
}

fn scan(hidden: &[String], show_hidden: bool, visible_dots: &[String]) -> Vec<Item> {
    let mut items = drives();
    if let Some(dir) = dirs::desktop_dir().or_else(|| dirs::home_dir().map(|h| h.join("Desktop"))) {
        items.extend(desktop_entries(&dir, show_hidden, visible_dots));
    }
    items.retain(|i| !hidden.iter().any(|h| h == i.kind));
    items
}

fn desktop_entries(dir: &Path, show_hidden: bool, visible_dots: &[String]) -> Vec<Item> {
    let mut files = Vec::new();
    if let Ok(entries) = dir.read_dir() {
        #[cfg(target_os = "linux")]
        let hidden_names = paw_core::dot_hidden::read(dir).unwrap_or_default();
        for entry in entries.flatten() {
            let name = entry.file_name();
            #[cfg(target_os = "linux")]
            if name == ".hidden" {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let dot = name.as_encoded_bytes().starts_with(b".")
                && !visible_dots.iter().any(|n| name == n.as_str());
            #[cfg(target_os = "linux")]
            let native_hidden = hidden_names.contains(name.as_encoded_bytes());
            #[cfg(windows)]
            let native_hidden = {
                use std::os::windows::fs::MetadataExt;
                let attrs = meta.file_attributes();
                if attrs & 6 == 4 {
                    continue;
                }
                attrs & 2 != 0
            };
            #[cfg(target_os = "freebsd")]
            let native_hidden = {
                use std::os::freebsd::fs::MetadataExt;
                libc::c_ulong::from(meta.st_flags()) & libc::UF_HIDDEN != 0
            };
            #[cfg(not(any(windows, target_os = "linux", target_os = "freebsd")))]
            let native_hidden = false;
            let is_hidden = dot || native_hidden;
            if is_hidden && !show_hidden {
                continue;
            }
            files.push(Item {
                hidden: is_hidden,
                path: entry.path(),
                kind: if meta.is_dir() { "folders" } else { "files" },
                modified: meta.modified().ok(),
            });
        }
        files.sort_by_cached_key(|f| f.path.to_string_lossy().to_lowercase());
    }
    files
}

fn preview(path: &Path) -> Option<Vec<u32>> {
    image::ImageFormat::from_path(path).ok()?;
    if path.metadata().ok()?.len() > 32 * 1024 * 1024 {
        return None;
    }
    let mut reader = image::ImageReader::open(path).ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?.thumbnail(128, 128).into_rgba8();
    let mut data = vec![img.width(), img.height()];
    data.extend(
        img.pixels()
            .map(|p| u32::from_be_bytes([p[3], p[0], p[1], p[2]])),
    );
    Some(data)
}

fn main() -> anyhow::Result<()> {
    // The parent owns stdin. Exit on logout even on a shared Xorg display.
    // The shell can request an immediate scan after a local operation.
    let (wake, changes) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        let mut buf = [0; 64];
        while let Ok(1..) = input.read(&mut buf) {
            let _ = wake.try_send(());
        }
        std::process::exit(0);
    });
    let hidden: Vec<_> = std::env::args().skip(1).collect();
    let show_hidden = hidden.iter().any(|s| s == "--show-hidden");
    let visible_dots: Vec<_> = hidden
        .iter()
        .filter_map(|s| s.strip_prefix("--visible-dot=").map(str::to_owned))
        .collect();
    let (conn, index) = x11rb::rust_connection::RustConnection::connect(None)?;
    let root = conn.setup().roots[index].root;
    let atom =
        |name: &[u8]| -> anyhow::Result<u32> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
    let title = atom(b"_NET_WM_NAME")?;
    let utf8 = atom(b"UTF8_STRING")?;
    let icon = atom(b"_NET_WM_ICON")?;
    let mut old: Option<Vec<Item>> = None;
    let mut windows: Vec<u32> = Vec::new();
    loop {
        let items = scan(&hidden, show_hidden, &visible_dots);
        if old.as_ref() != Some(&items) {
            let mut ids = Vec::new();
            let mut existing: std::collections::HashMap<_, _> = old
                .iter()
                .flatten()
                .zip(windows.iter().copied())
                .map(|(item, id)| (&item.path, (item, id)))
                .collect();
            for item in &items {
                if let Some((_, id)) = existing
                    .get(&item.path)
                    .filter(|(previous, _)| *previous == item)
                {
                    ids.push(*id);
                    existing.remove(&item.path);
                    continue;
                }
                let id = conn.generate_id()?;
                conn.create_window(
                    0,
                    id,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    0,
                    &CreateWindowAux::new(),
                )?;
                let prefix = if item.hidden { "hidden:" } else { "" };
                let name = format!("{prefix}{}\n{}", item.kind, item.path.display());
                conn.change_property8(PropMode::REPLACE, id, title, utf8, name.as_bytes())?;
                if item.kind == "files"
                    && let Some(data) = preview(&item.path)
                {
                    conn.change_property32(PropMode::REPLACE, id, icon, AtomEnum::CARDINAL, &data)?;
                }
                ids.push(id);
            }
            conn.get_input_focus()?.reply()?;
            println!(
                "{}",
                ids.iter().map(u32::to_string).collect::<Vec<_>>().join(" ")
            );
            std::io::stdout().flush()?;
            for (_, id) in existing.into_values() {
                conn.destroy_window(id)?;
            }
            windows = ids;
            old = Some(items);
        }
        let _ = changes.recv_timeout(Duration::from_secs(2));
        conn.get_input_focus()?.reply()?;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hidden_entries_and_dotfile_exceptions() {
        let dir = std::env::temp_dir().join(format!(
            "paw-scan-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join(".folder")).unwrap();
        std::fs::write(dir.join(".file"), b"x").unwrap();
        std::fs::write(dir.join("plain"), b"x").unwrap();
        let normal = super::desktop_entries(&dir, false, &[]);
        assert_eq!(normal.len(), 1);
        assert!(!normal[0].hidden);
        let all = super::desktop_entries(&dir, true, &[]);
        assert_eq!(all.iter().filter(|e| e.hidden).count(), 2);
        let restored = super::desktop_entries(&dir, false, &[".file".into()]);
        assert_eq!(restored.len(), 2);
        assert!(restored.iter().all(|e| !e.hidden));
        std::fs::remove_file(dir.join(".file")).unwrap();
        std::fs::remove_file(dir.join("plain")).unwrap();
        std::fs::remove_dir(dir.join(".folder")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
