//! Desktop entries (the XDG Desktop Entry specification): the installed
//! applications, their names and icons, how to start them, and which one a
//! window belongs to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_core::AppEntry;
use paw_core::catalog::{Category, Installed};

#[derive(Clone, Debug, Default)]
pub struct DesktopEntry {
    /// The desktop file id: `org.gnome.Nautilus` for
    /// `applications/org.gnome.Nautilus.desktop`.
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub exec: String,
    pub icon: Option<String>,
    pub terminal: bool,
    /// Listed in the Apps window (not `NoDisplay`, shown in this desktop).
    pub listed: bool,
    pub startup_wm_class: Option<String>,
    pub category: Option<Category>,
}

impl DesktopEntry {
    /// The program the entry starts (its `Exec` without arguments), as a
    /// file name: what a window's `/proc/<pid>/exe` is compared with.
    pub fn program(&self) -> Option<String> {
        let first = split_exec(&self.exec).into_iter().next()?;
        // `env VAR=x prog`, `flatpak run ...`: the interesting word is later.
        let words = split_exec(&self.exec);
        let program = if first == "env" {
            words.iter().skip(1).find(|w| !w.contains('=')).cloned()?
        } else {
            first
        };
        Some(
            Path::new(&program)
                .file_name()?
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// The window class its windows are expected to have.
    pub fn window_class(&self) -> String {
        self.startup_wm_class
            .clone()
            .unwrap_or_else(|| self.id.clone())
    }
}

/// Every desktop entry, by id; entries earlier in `XDG_DATA_DIRS` win.
/// Scanned again when older than a few seconds.
pub fn entries() -> Arc<Vec<DesktopEntry>> {
    static CACHE: Mutex<Option<(Instant, Arc<Vec<DesktopEntry>>)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    if let Some((when, entries)) = &*cache
        && when.elapsed() < Duration::from_secs(10)
    {
        return entries.clone();
    }
    let entries = Arc::new(scan());
    *cache = Some((Instant::now(), entries.clone()));
    entries
}

fn scan() -> Vec<DesktopEntry> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut by_id: HashMap<String, DesktopEntry> = HashMap::new();
    for dir in crate::data_dirs() {
        let base = dir.join("applications");
        let mut files = Vec::new();
        collect(&base, &mut files);
        for path in files {
            let id = path
                .strip_prefix(&base)
                .unwrap_or(&path)
                .with_extension("")
                .to_string_lossy()
                .replace('/', "-");
            if by_id.contains_key(&id) {
                continue;
            }
            // A hidden entry in a more important directory still masks
            // the ones below it: insert it, unlisted.
            if let Some(entry) = parse(&path, id.clone(), &desktops) {
                by_id.insert(id, entry);
            }
        }
    }
    let mut entries: Vec<DesktopEntry> = by_id.into_values().collect();
    entries.sort_by_key(|e| e.name.to_lowercase());
    entries
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "desktop") {
            out.push(path);
        }
    }
}

/// Locale names to try for `Name[...]`, most specific first ("ru_RU", "ru").
fn locales() -> &'static [String] {
    static LOCALES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    LOCALES.get_or_init(|| {
        let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
            .unwrap_or_default();
        // ll_CC.encoding@modifier
        let base = raw
            .split('.')
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("");
        let mut out = Vec::new();
        if base.is_empty() || base == "C" || base == "POSIX" {
            return out;
        }
        out.push(base.to_string());
        if let Some((lang, _)) = base.split_once('_') {
            out.push(lang.to_string());
        }
        out
    })
}

fn parse(path: &Path, id: String, desktops: &[String]) -> Option<DesktopEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut keys: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            keys.entry(k.trim().to_string())
                .or_insert_with(|| unescape(v.trim()));
        }
    }
    if keys.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    let localized = |key: &str| {
        locales()
            .iter()
            .find_map(|l| keys.get(&format!("{key}[{l}]")))
            .or_else(|| keys.get(key))
            .cloned()
    };
    let flag = |key: &str| keys.get(key).is_some_and(|v| v == "true");
    let list = |key: &str| -> Vec<String> {
        keys.get(key)
            .map(|v| {
                v.split(';')
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase)
                    .collect()
            })
            .unwrap_or_default()
    };
    let only = list("OnlyShowIn");
    let not = list("NotShowIn");
    let shown_here = (only.is_empty() || only.iter().any(|d| desktops.contains(d)))
        && !not.iter().any(|d| desktops.contains(d));
    let try_exec_ok = keys.get("TryExec").is_none_or(|t| {
        let p = Path::new(t);
        if p.is_absolute() {
            p.is_file()
        } else {
            crate::on_path(t)
        }
    });
    let exec = keys.get("Exec").cloned().unwrap_or_default();
    let categories: Vec<&str> = keys
        .get("Categories")
        .map(|v| v.split(';').map(str::trim).collect())
        .unwrap_or_default();
    Some(DesktopEntry {
        id,
        path: path.to_path_buf(),
        name: localized("Name").unwrap_or_default(),
        listed: !flag("NoDisplay")
            && !flag("Hidden")
            && shown_here
            && try_exec_ok
            && !exec.is_empty(),
        exec,
        icon: keys.get("Icon").cloned().filter(|s| !s.is_empty()),
        terminal: flag("Terminal"),
        category: Category::of_desktop_entry(&categories),
        startup_wm_class: keys
            .get("StartupWMClass")
            .cloned()
            .filter(|s| !s.is_empty()),
    })
}

/// Desktop entry string escapes: `\s`, `\n`, `\t`, `\r`, `\\`.
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Splits an `Exec` value into words: double quotes group, and inside them
/// a backslash escapes `"`, `` ` ``, `$` and `\`.
fn split_exec(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            c => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The command line an entry runs with `files` (field codes expanded).
fn command_line(entry: &DesktopEntry, files: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for word in split_exec(&entry.exec) {
        match word.as_str() {
            "%f" | "%u" => {
                if let Some(f) = files.first() {
                    out.push(f.clone());
                }
            }
            "%F" | "%U" => {
                out.extend(files.iter().cloned());
            }
            "%i" => {
                if let Some(icon) = &entry.icon {
                    out.push("--icon".into());
                    out.push(icon.clone());
                }
            }
            _ => {
                let mut expanded = String::new();
                let mut chars = word.chars();
                while let Some(c) = chars.next() {
                    if c != '%' {
                        expanded.push(c);
                        continue;
                    }
                    match chars.next() {
                        Some('%') => expanded.push('%'),
                        Some('c') => expanded.push_str(&entry.name),
                        Some('k') => expanded.push_str(&entry.path.to_string_lossy()),
                        // Deprecated or unknown codes are dropped.
                        _ => {}
                    }
                }
                out.push(expanded);
            }
        }
    }
    out
}

/// The terminal to run `Terminal=true` entries in, with the words that
/// make it run a command.
fn terminal() -> Option<Vec<String>> {
    let candidates: &[&[&str]] = &[
        &["x-terminal-emulator", "-e"],
        &["ptyxis", "--"],
        &["gnome-terminal", "--"],
        &["kgx", "--"],
        &["konsole", "-e"],
        &["xfce4-terminal", "-x"],
        &["alacritty", "-e"],
        &["kitty"],
        &["foot"],
        &["xterm", "-e"],
    ];
    candidates
        .iter()
        .find(|c| crate::on_path(c[0]))
        .map(|c| c.iter().map(|s| s.to_string()).collect())
}

/// Starts the app of a desktop entry, with files or URLs to open.
pub fn launch(entry: &DesktopEntry, files: &[String]) -> anyhow::Result<()> {
    let mut argv = command_line(entry, files);
    if entry.terminal {
        let mut term = terminal().ok_or_else(|| anyhow::anyhow!("no terminal found"))?;
        term.append(&mut argv);
        argv = term;
    }
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("{}: empty Exec", entry.path.display()))?;
    let mut command = Command::new(program);
    paw_core::launch::app_env(command.args(args));
    if let Some(home) = dirs::home_dir() {
        command.current_dir(home);
    }
    crate::spawn(&mut command)
        .map_err(|err| anyhow::anyhow!("{}: {program}: {err}", entry.path.display()))
}

/// The entry a pin's command names: a `.desktop` path, a desktop file id
/// (with or without `.desktop`), or a program.
pub fn for_command(command: &str) -> Option<DesktopEntry> {
    let entries = entries();
    let path = Path::new(command);
    if command.ends_with(".desktop") && path.is_absolute() {
        if let Some(e) = entries.iter().find(|e| e.path == path) {
            return Some(e.clone());
        }
        return parse(path, path.file_stem()?.to_string_lossy().into_owned(), &[]);
    }
    let id = command.strip_suffix(".desktop").unwrap_or(command);
    if let Some(e) = entries.iter().find(|e| e.id == id) {
        return Some(e.clone());
    }
    let program = path.file_name()?.to_string_lossy();
    entries
        .iter()
        .filter(|e| e.program().as_deref() == Some(&*program))
        // Prefer a listed entry without arguments: the app itself.
        .max_by_key(|e| (e.listed, split_exec(&e.exec).len() <= 2))
        .cloned()
}

/// The entry a window belongs to, by its class (`WM_CLASS`) or, failing
/// that, the program running it.
pub fn for_window(class: &str, exe: Option<&Path>) -> Option<DesktopEntry> {
    let entries = entries();
    let class_l = class.to_lowercase();
    let by_class = entries
        .iter()
        .find(|e| {
            e.startup_wm_class
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(class))
        })
        .or_else(|| entries.iter().find(|e| e.id.eq_ignore_ascii_case(class)))
        // org.gnome.Nautilus for class "nautilus".
        .or_else(|| {
            entries
                .iter()
                .find(|e| e.id.to_lowercase().rsplit('.').next() == Some(&class_l))
        });
    if let Some(e) = by_class {
        return Some(e.clone());
    }
    let exe = exe?.file_name()?.to_string_lossy().into_owned();
    entries
        .iter()
        .filter(|e| e.program().as_deref() == Some(exe.as_str()))
        .max_by_key(|e| e.listed)
        .cloned()
}

/// The default app for a MIME type (`inode/directory`: the file manager),
/// as the MIME Applications Associations specification has it: the first
/// installed entry under `[Default Applications]` in the `mimeapps.list`
/// files, the desktop's own (`pawshell-mimeapps.list`) before the general
/// one, the user's configuration before the system's, then the
/// `applications` data directories.
pub fn default_for(mime: &str) -> Option<DesktopEntry> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(|d| format!("{}-mimeapps.list", d.to_lowercase()))
        .collect();
    let mut dirs: Vec<PathBuf> = dirs::config_dir().into_iter().collect();
    let config = std::env::var("XDG_CONFIG_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    dirs.extend(
        config
            .split(':')
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );
    dirs.extend(
        crate::data_dirs()
            .into_iter()
            .map(|d| d.join("applications")),
    );
    let entries = entries();
    for dir in dirs {
        let names = desktops.iter().map(String::as_str).chain(["mimeapps.list"]);
        for name in names {
            let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
                continue;
            };
            for id in defaults_in(&text, mime) {
                let id = id.strip_suffix(".desktop").unwrap_or(id);
                if let Some(e) = entries.iter().find(|e| e.id == id) {
                    return Some(e.clone());
                }
            }
        }
    }
    None
}

/// The desktop file ids `[Default Applications]` gives for `mime`.
fn defaults_in<'a>(text: &'a str, mime: &str) -> Vec<&'a str> {
    let mut in_defaults = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_defaults = line == "[Default Applications]";
        } else if in_defaults
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == mime
        {
            return value
                .split(';')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect();
        }
    }
    Vec::new()
}

/// The Apps window's list: every listed entry, by name.
pub fn launchable() -> Vec<AppEntry> {
    entries()
        .iter()
        .filter(|e| e.listed && !e.name.is_empty())
        .map(|e| AppEntry {
            name: e.name.clone(),
            target: e.path.clone(),
            children: Vec::new(),
        })
        .collect()
}

/// The same, with how much each is used and where it is in the menu (which
/// is made of the categories).
pub fn installed() -> Installed {
    let entries = entries();
    let categories: HashMap<PathBuf, Category> = (entries.iter())
        .filter_map(|e| Some((e.path.clone(), e.category?)))
        .collect();
    Installed {
        apps: launchable(),
        usage: crate::usage::of_apps(),
        folders: (categories.iter())
            .map(|(path, category)| (path.clone(), vec![category.name().to_string()]))
            .collect(),
        categories,
        // An app's target is its desktop entry already.
        shortcuts: HashMap::new(),
        // Packages are the distribution's to remove.
        removals: HashMap::new(),
    }
}

/// Has the file manager open its window about a file.
pub fn show_properties(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    const MANAGER: &str = "org.freedesktop.FileManager1";
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    let shown = zbus::blocking::Connection::session().and_then(|bus| {
        bus.call_method(
            Some(MANAGER),
            "/org/freedesktop/FileManager1",
            Some(MANAGER),
            "ShowItemProperties",
            &(vec![uri], ""),
        )
    });
    if let Err(err) = shown {
        log::warn!("properties of {}: {err}", path.display());
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn mimeapps_defaults() {
        let text = "[Added Associations]\ninode/directory=a.desktop;\n\n\
                    [Default Applications]\ninode/directory=org.gnome.Nautilus.desktop;b.desktop\n";
        assert_eq!(
            super::defaults_in(text, "inode/directory"),
            ["org.gnome.Nautilus.desktop", "b.desktop"]
        );
        assert!(super::defaults_in(text, "text/plain").is_empty());
    }
    use super::*;

    #[test]
    fn exec_words_and_codes() {
        assert_eq!(
            split_exec(r#"sh -c "echo \"hi\" there" %U"#),
            vec!["sh", "-c", r#"echo "hi" there"#, "%U"]
        );
        let entry = DesktopEntry {
            exec: "/usr/bin/firefox --name %c %u".into(),
            name: "Firefox".into(),
            ..Default::default()
        };
        assert_eq!(
            command_line(&entry, &["https://a.b".into()]),
            vec!["/usr/bin/firefox", "--name", "Firefox", "https://a.b"]
        );
        assert_eq!(entry.program().as_deref(), Some("firefox"));
        let env = DesktopEntry {
            exec: "env FOO=1 /opt/app/bin/app %F".into(),
            ..Default::default()
        };
        assert_eq!(env.program().as_deref(), Some("app"));
    }
}
