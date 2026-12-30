//! Where apps belong: their folders in the Start menu, and what kind they
//! are.
//!
//! Windows has no categories of apps (Start gets the ones it shows from
//! elsewhere), so the kind is told from what the system does know: which
//! programs open which files and links, what Game Bar took for a game, and
//! which folders of the menu are Windows' own tools.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use paw_core::AppEntry;
use paw_core::catalog::Category;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::UI::Shell::{
    ASSOC_FILTER_RECOMMENDED, IEnumAssocHandlers, SHAssocEnumHandlers,
    SHAssocEnumHandlersForProtocolByApplication,
};
use windows::core::{HSTRING, PWSTR, w};

use crate::apps::{self, Started};
use crate::from_wide;

/// The shortcuts of apps in the Start menu, and the folders they are in, by
/// target. Matched by name, else by what the shortcut starts.
pub fn folders(
    apps: &[AppEntry],
    programs: &HashMap<PathBuf, Started>,
) -> HashMap<PathBuf, (PathBuf, Vec<String>)> {
    let by_name: HashMap<String, &AppEntry> =
        apps.iter().map(|a| (a.name.to_lowercase(), a)).collect();
    let by_start: HashMap<&Started, &PathBuf> = programs.iter().map(|(t, s)| (s, t)).collect();
    let mut found: HashMap<PathBuf, (PathBuf, Vec<String>)> = HashMap::new();
    for root in apps::roots() {
        in_folders(apps::scan(&root, 0), &mut Vec::new(), &mut |link, path| {
            let target = by_name
                .get(&link.name.to_lowercase())
                .map(|app| app.target.clone())
                .or_else(|| {
                    let start = apps::started(&apps::shell_item(&link.target)?)?;
                    by_start.get(&start).map(|t| (*t).clone())
                });
            if let Some(target) = target {
                let here = (link.target.clone(), path.to_vec());
                found.entry(target).or_insert(here);
            }
        });
    }
    found
}

/// Calls `each` with everything that is there, and the folder it is in.
fn in_folders(
    entries: Vec<AppEntry>,
    path: &mut Vec<String>,
    each: &mut impl FnMut(&AppEntry, &[String]),
) {
    for entry in entries {
        if entry.children.is_empty() {
            each(&entry, path);
        } else {
            path.push(entry.name);
            in_folders(entry.children, path, each);
            path.pop();
        }
    }
}

/// What kind the apps are, by target; those nothing tells of are missing
/// (`openers`: from [`openers`]).
pub fn categories(
    apps: &[AppEntry],
    programs: &HashMap<PathBuf, Started>,
    folders: &HashMap<PathBuf, Vec<String>>,
    openers: &HashMap<String, Category>,
) -> HashMap<PathBuf, Category> {
    let games = games();
    let windows = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".into())
        .to_lowercase();
    apps.iter()
        .filter_map(|app| {
            let program = programs
                .get(&app.target)
                .map(|(program, _)| program.as_str());
            let category = if program.is_some_and(|p| is_game(p, &games)) {
                Category::Games
            } else if let Some(category) = program
                .and_then(|p| openers.get(p))
                .or_else(|| openers.get(&app.name.to_lowercase()))
            {
                *category
            } else if match folders.get(&app.target) {
                // Another's menu may start Windows' own console.
                Some(folder) => is_systems(folder),
                None => program.is_some_and(|p| Path::new(p).starts_with(&windows)),
            } {
                Category::System
            } else {
                return None;
            };
            Some((app.target.clone(), category))
        })
        .collect()
}

/// Windows' own folders of the Start menu.
fn is_systems(folder: &[String]) -> bool {
    const FOLDERS: [&str; 6] = [
        "Accessibility",
        "Accessories",
        "Administrative Tools",
        "Maintenance",
        "System Tools",
        "Windows PowerShell",
    ];
    folder
        .first()
        .is_some_and(|f| FOLDERS.contains(&f.as_str()))
}

fn is_game(program: &str, games: &[String]) -> bool {
    program.starts_with("steam://rungameid/")
        || program.contains(r"\steamapps\common\")
        || games.iter().any(|g| g == program)
}

/// Programs Game Bar took for games, in lower case.
fn games() -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        let store = w!(r"System\GameConfigStore\Children");
        if RegOpenKeyExW(HKEY_CURRENT_USER, store, None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return found;
        }
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let result = RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if result != ERROR_SUCCESS {
                break;
            }
            let mut path = [0u16; 1024];
            let mut size = size_of_val(&path) as u32;
            let read = RegGetValueW(
                key,
                &HSTRING::from(from_wide(&name)),
                w!("MatchedExeFullPath"),
                RRF_RT_REG_SZ,
                None,
                Some(path.as_mut_ptr().cast()),
                Some(&mut size),
            );
            if read == ERROR_SUCCESS {
                found.push(from_wide(&path).to_lowercase());
            }
        }
        let _ = RegCloseKey(key);
    }
    found
}

/// Files that tell the kind of a program that opens them. Not those that
/// all sorts of programs open (`.txt`, `.zip`, `.html`).
const FILES: [(Category, &[&str]); 5] = [
    (
        Category::Media,
        &[".mp3", ".flac", ".ogg", ".mp4", ".mkv", ".avi", ".m3u"],
    ),
    (
        Category::Graphics,
        &[
            ".psd", ".bmp", ".jpg", ".tif", ".stl", ".3mf", ".xcf", ".clip",
        ],
    ),
    (
        Category::Office,
        &[
            ".doc", ".docx", ".xlsx", ".pptx", ".odt", ".rtf", ".pdf", ".one",
        ],
    ),
    (
        Category::Development,
        &[".cpp", ".cs", ".py", ".js", ".json", ".sln", ".java", ".rs"],
    ),
    (Category::Utilities, &[".7z", ".rar", ".iso", ".vhd"]),
];

/// Links whose programs are for the network, whatever else they open.
const LINKS: [&str; 6] = ["http", "mailto", "irc", "tel", "magnet", "ftp"];

/// Programs (path in lower case) and apps (name in lower case) that open
/// files and links, and the kind that tells. Asked once in a while: it
/// takes long, and changes little.
pub fn openers() -> HashMap<String, Category> {
    const GOOD_FOR: Duration = Duration::from_secs(3600);
    static KNOWN: Mutex<Option<(Instant, HashMap<String, Category>)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap();
    if let Some((when, openers)) = &*known
        && when.elapsed() < GOOD_FOR
    {
        return openers.clone();
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // What part of a kind's files each opens.
    let mut parts: HashMap<String, Vec<(Category, f32)>> = HashMap::new();
    let mut openers = HashMap::new();
    for (category, extensions) in FILES {
        for extension in extensions {
            let list = unsafe {
                SHAssocEnumHandlers(&HSTRING::from(*extension), ASSOC_FILTER_RECOMMENDED)
            };
            for name in list.map(names).unwrap_or_default() {
                let parts = parts.entry(name).or_default();
                let part = 1. / extensions.len() as f32;
                match parts.iter_mut().find(|(c, _)| *c == category) {
                    Some((_, sum)) => *sum += part,
                    None => parts.push((category, part)),
                }
            }
        }
    }
    for (name, mut parts) in parts {
        // Editors and such open archives too: those tell only alone.
        if parts.len() > 1 {
            parts.retain(|(c, _)| *c != Category::Utilities);
        }
        if let Some((category, _)) = parts.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
            openers.insert(name, category);
        }
    }
    for link in LINKS {
        let list: windows::core::Result<IEnumAssocHandlers> =
            unsafe { SHAssocEnumHandlersForProtocolByApplication(&HSTRING::from(link)) };
        for name in list.map(names).unwrap_or_default() {
            openers.insert(name, Category::Internet);
        }
    }
    *known = Some((Instant::now(), openers.clone()));
    openers
}

/// The programs' paths and the names shown, in lower case.
fn names(list: IEnumAssocHandlers) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let mut next = [None];
        let mut fetched = 0;
        if unsafe { list.Next(&mut next, Some(&mut fetched)) }.is_err() || fetched == 0 {
            return out;
        }
        let Some(handler) = next[0].take() else {
            return out;
        };
        let both = unsafe { [handler.GetName(), handler.GetUIName()] };
        for name in both.into_iter().flatten() {
            out.push(unsafe { apps::take(name) }.to_lowercase());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_folders_and_games() {
        let app = |name: &str, children| AppEntry {
            name: name.into(),
            target: name.into(),
            children,
        };
        let menu = vec![
            app("Loose", vec![]),
            app(
                "Kits",
                vec![app("One", vec![]), app("Tools", vec![app("Two", vec![])])],
            ),
        ];
        let mut found = Vec::new();
        in_folders(menu, &mut Vec::new(), &mut |app, path| {
            found.push(format!("{}: {}", app.name, path.join("/")))
        });
        assert_eq!(found, ["Loose: ", "One: Kits", "Two: Kits/Tools"]);

        let games = [r"c:\games\a.exe".to_string()];
        assert!(is_game(r"c:\games\a.exe", &games));
        assert!(is_game("steam://rungameid/570", &games));
        assert!(!is_game(r"c:\games\b.exe", &games));
    }
}
