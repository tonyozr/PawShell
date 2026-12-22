//! Installed applications: the Start menu's shortcut folders (per user and
//! for all users), merged into one tree.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use paw_core::AppEntry;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, HSTRING, Interface, PWSTR};

fn roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(data) = std::env::var("ProgramData") {
        roots.push(Path::new(&data).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs"));
    }
    roots
}

/// Every launchable app, flat and sorted: the shell's Apps folder (what
/// Start lists, Store apps included, with their display names). Each
/// target is `shell:AppsFolder\<id>`, which both `ShellExecute` and the
/// icon loader understand. Explorer is what keeps that folder up to date,
/// so without it newly installed apps are missing there: their Start menu
/// shortcuts are added. Falls back to the Start menu folders.
pub fn launchable() -> Vec<AppEntry> {
    let mut apps = match apps_folder() {
        Ok((mut apps, known)) if !apps.is_empty() => {
            let missing = missing_shortcuts(&apps, known);
            apps.extend(missing);
            apps
        }
        result => {
            if let Err(err) = result {
                log::warn!("Apps folder: {err:#}; using Start menu folders");
            }
            let mut flat = Vec::new();
            flatten(installed(), &mut flat);
            flat
        }
    };
    apps.retain(|a| is_app_name(&a.name));
    // Same name twice: keep the real app over a browser's web app.
    apps.sort_by_key(|a| (a.name.to_lowercase(), is_web_app(a)));
    apps.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    apps
}

fn is_web_app(app: &AppEntry) -> bool {
    let target = app.target.to_string_lossy();
    target.contains("._crx_") || target.contains("MSEdge._")
}

/// What a shortcut starts: the program and its arguments, in lower case.
type Started = (String, String);

/// Start menu shortcuts to programs the Apps folder does not list, under
/// any name (`known`: what its entries start).
fn missing_shortcuts(listed: &[AppEntry], mut known: HashSet<Started>) -> Vec<AppEntry> {
    let names: HashSet<String> = listed.iter().map(|a| a.name.to_lowercase()).collect();
    let mut shortcuts = Vec::new();
    for root in roots() {
        flatten(scan(&root, 0), &mut shortcuts);
    }
    shortcuts.retain_mut(|app| {
        if !has_extension(&app.target, &["lnk"]) || names.contains(&app.name.to_lowercase()) {
            return false;
        }
        // The name as shown: Windows' own shortcuts have translated ones.
        if let Some(name) = shown_name(&app.target) {
            app.name = name;
        }
        !names.contains(&app.name.to_lowercase())
    });
    shortcuts.retain(|app| {
        shell_item(&app.target)
            .and_then(|item| started(&item))
            .is_some_and(|what| {
                let program = Path::new(&what.0);
                has_extension(program, &["exe", "com", "bat", "cmd", "msc"])
                    && !is_uninstaller(&what)
                    && program.is_file()
                    && known.insert(what)
            })
    });
    shortcuts
}

fn has_extension(path: &Path, any: &[&str]) -> bool {
    path.extension()
        .is_some_and(|e| any.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Uninstallers by what they run: their shortcuts' names come in every
/// language.
fn is_uninstaller((program, arguments): &Started) -> bool {
    Path::new(program)
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().starts_with("unins"))
        || arguments.contains("uninstall")
}

fn started(item: &IShellItem2) -> Option<Started> {
    let program = item_text(item, &LINK_TARGET)?;
    let arguments = item_text(item, &LINK_ARGUMENTS).unwrap_or_default();
    Some((program.to_lowercase(), arguments.trim().to_lowercase()))
}

/// `System.Link.TargetParsingPath`
const LINK_TARGET: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25),
    pid: 2,
};
/// `System.Link.Arguments`
const LINK_ARGUMENTS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x436f2667_14e2_4feb_b30a_146c53b5b674),
    pid: 100,
};

fn shell_item(path: &Path) -> Option<IShellItem2> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()
    }
}

/// A text property of a shortcut, or of an Apps folder entry made from one.
fn item_text(item: &IShellItem2, key: &PROPERTYKEY) -> Option<String> {
    let text = unsafe { take(item.GetString(key).ok()?) };
    (!text.is_empty()).then_some(text)
}

fn shown_name(path: &Path) -> Option<String> {
    let item = shell_item(path)?;
    let name = unsafe { take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?) };
    (!name.is_empty()).then_some(name)
}

/// Copies a string the shell allocated, and frees it.
unsafe fn take(text: PWSTR) -> String {
    let s = unsafe { text.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(text.0 as *const _)) };
    s
}

fn flatten(entries: Vec<AppEntry>, out: &mut Vec<AppEntry>) {
    for entry in entries {
        if entry.children.is_empty() {
            out.push(entry);
        } else {
            flatten(entry.children, out);
        }
    }
}

/// The Apps folder's entries, and what those made from shortcuts start.
fn apps_folder() -> anyhow::Result<(Vec<AppEntry>, HashSet<Started>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let folder: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut out = Vec::new();
        let mut known = HashSet::new();
        loop {
            let mut batch = [None];
            let mut fetched = 0;
            if items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else { break };
            let (Ok(name), Ok(id)) = (
                item.GetDisplayName(SIGDN_NORMALDISPLAY),
                item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING),
            ) else {
                continue;
            };
            let (name, id) = (take(name), take(id));
            known.extend(item.cast().ok().and_then(|item| started(&item)));
            // Web links and documents pinned to Start are not apps.
            let lower = id.to_lowercase();
            if lower.starts_with("http")
                || lower.ends_with(".url")
                || lower.ends_with(".txt")
                || lower.ends_with(".chm")
                || lower.ends_with(".pdf")
                || lower.ends_with(".html")
            {
                continue;
            }
            out.push(AppEntry {
                name,
                target: PathBuf::from(format!("shell:AppsFolder\\{id}")),
                children: Vec::new(),
            });
        }
        Ok((out, known))
    }
}

/// The application tree, sorted, with single-item folders flattened and
/// uninstallers, help files and similar clutter left out.
pub fn installed() -> Vec<AppEntry> {
    let mut all = Vec::new();
    for root in roots() {
        merge(&mut all, scan(&root, 0));
    }
    finish(all)
}

fn scan(dir: &Path, depth: usize) -> Vec<AppEntry> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if kind.is_dir() {
            if depth < 3 && name != "Startup" {
                let children = scan(&path, depth + 1);
                if !children.is_empty() {
                    out.push(AppEntry {
                        name: path.file_name().unwrap().to_string_lossy().into_owned(),
                        target: PathBuf::new(),
                        children,
                    });
                }
            }
        } else if is_app(&path, &name) {
            out.push(AppEntry {
                name,
                target: path,
                children: Vec::new(),
            });
        }
    }
    out
}

fn is_app(path: &Path, name: &str) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "lnk" | "url" | "appref-ms" | "exe") {
        return false;
    }
    is_app_name(name)
}

fn is_app_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    const CLUTTER: [&str; 8] = [
        "uninstall",
        "deinstall",
        "удалить",
        "readme",
        "read me",
        "license",
        "release notes",
        "help",
    ];
    !CLUTTER.iter().any(|c| lower.contains(c))
}

/// Folders of the same name from both roots become one.
fn merge(into: &mut Vec<AppEntry>, from: Vec<AppEntry>) {
    for entry in from {
        let same = into.iter_mut().find(|e| {
            e.name.eq_ignore_ascii_case(&entry.name)
                && e.target.as_os_str().is_empty() == entry.target.as_os_str().is_empty()
        });
        match same {
            Some(existing) if existing.target.as_os_str().is_empty() => {
                merge(&mut existing.children, entry.children)
            }
            Some(_) => {} // duplicate shortcut
            None => into.push(entry),
        }
    }
}

fn finish(entries: Vec<AppEntry>) -> Vec<AppEntry> {
    let mut out = Vec::new();
    for mut entry in entries {
        if entry.target.as_os_str().is_empty() {
            entry.children = finish(entry.children);
            match entry.children.len() {
                0 => {}
                // "Foo\Foo.lnk": just show Foo.
                1 => out.push(entry.children.pop().unwrap()),
                _ => out.push(entry),
            }
        } else {
            out.push(entry);
        }
    }
    // Folders first, as in a file browser? No: one alphabetical list reads
    // better in a menu; folders are marked by their arrow.
    out.sort_by_key(|e| e.name.to_lowercase());
    out
}

/// The executable behind an app of the list: a Start menu shortcut, or an
/// Apps folder entry (`shell:AppsFolder\<id>`). Matches it to its running
/// windows. It is the shortcut's target, a known-folder path
/// (`{GUID}\dir\app.exe`), or a Store app's executable read from its
/// package manifest. `None` when there is none to find.
pub fn executable_of(target: &Path) -> Option<PathBuf> {
    let text = target.to_string_lossy();
    let exe = |p: PathBuf| (has_extension(&p, &["exe"]) && p.is_file()).then_some(p);
    // A desktop app's shortcut: where it points.
    if let Some(found) = shell_item(target)
        .and_then(|item| item_text(&item, &LINK_TARGET))
        .and_then(|p| exe(p.into()))
    {
        return Some(found);
    }
    let id = text
        .strip_prefix("shell:AppsFolder\\")
        .or_else(|| text.strip_prefix("shell:appsfolder\\"))?;
    // `{known folder}\rest`.
    if let Some(rest) = id.strip_prefix('{')
        && let Some((guid, path)) = rest.split_once("}\\")
        && let Ok(guid) = GUID::try_from(guid)
    {
        let folder = unsafe {
            windows::Win32::UI::Shell::SHGetKnownFolderPath(
                &guid,
                windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG(0),
                None,
            )
            .ok()
            .map(|s| {
                let p = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as *const _));
                p
            })
        };
        if let Some(found) = folder.and_then(|f| exe(Path::new(&f).join(path))) {
            return Some(found);
        }
    }
    // A Store app: `<family>!<app>`.
    let (family, app) = id.split_once('!')?;
    let dir = package_path(family)?;
    let manifest = std::fs::read_to_string(dir.join("AppxManifest.xml")).ok()?;
    let executable = manifest_executable(&manifest, app)?;
    exe(dir.join(executable))
}

/// Install folder of the (first) package of a package family.
pub(crate) fn package_path(family: &str) -> Option<PathBuf> {
    use windows::Win32::Storage::Packaging::Appx::{
        GetPackagePathByFullName, GetPackagesByPackageFamily,
    };
    use windows::core::{HSTRING, PWSTR};
    unsafe {
        let family = HSTRING::from(family);
        let (mut count, mut length) = (0u32, 0u32);
        let _ = GetPackagesByPackageFamily(&family, &mut count, None, &mut length, None);
        if count == 0 || length == 0 {
            return None;
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buffer = vec![0u16; length as usize];
        if GetPackagesByPackageFamily(
            &family,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut length,
            Some(PWSTR(buffer.as_mut_ptr())),
        )
        .is_err()
        {
            return None;
        }
        let full = names.first()?.to_string().ok()?;
        let full = HSTRING::from(full);
        let mut length = 0u32;
        let _ = GetPackagePathByFullName(&full, &mut length, None);
        let mut path = vec![0u16; length as usize];
        if GetPackagePathByFullName(&full, &mut length, Some(PWSTR(path.as_mut_ptr()))).is_err() {
            return None;
        }
        let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
    }
}

/// The `Executable` of `<Application Id="app" …>` in a package manifest.
pub(crate) fn manifest_executable(manifest: &str, app: &str) -> Option<String> {
    let attribute = |tag: &str, name: &str| -> Option<String> {
        let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        let end = tag[at..].find('"')?;
        Some(tag[at..at + end].to_string())
    };
    let mut rest = manifest;
    while let Some(start) = rest.find("<Application ") {
        let tag_end = rest[start..].find('>')? + start;
        let tag = &rest[start..tag_end];
        if attribute(tag, "Id").as_deref() == Some(app) {
            return attribute(tag, "Executable").map(|e| e.replace('/', "\\"));
        }
        rest = &rest[tag_end..];
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn knows_uninstallers() {
        let is = |program: &str, arguments: &str| {
            super::is_uninstaller(&(program.to_string(), arguments.to_string()))
        };
        assert!(is(r"c:\foo\unins000.exe", ""));
        assert!(is(r"c:\foo\uninstaller.exe", "--from-startmenu"));
        assert!(is(r"c:\foo\setup.exe", "uninstall"));
        assert!(!is(r"c:\foo\launcher.exe", "--from-startmenu"));
    }

    /// Prints what the Apps folder lacks on this computer.
    #[test]
    #[ignore = "reads this computer's Start menu"]
    fn lists_missing_shortcuts() {
        let start = std::time::Instant::now();
        let (listed, known) = super::apps_folder().unwrap();
        let folder = start.elapsed();
        for app in super::missing_shortcuts(&listed, known) {
            let exe = super::executable_of(&app.target);
            println!("{} | {} | {exe:?}", app.name, app.target.display());
        }
        println!(
            "{} apps in {folder:?}, all {:?}",
            listed.len(),
            start.elapsed()
        );
    }

    #[test]
    fn finds_the_executable() {
        let m = r#"<Applications><Application Id="Other" Executable="a.exe"/>
            <Application Id="App" Executable="Calc/CalculatorApp.exe" EntryPoint="x"></Application>"#;
        assert_eq!(
            super::manifest_executable(m, "App").as_deref(),
            Some("Calc\\CalculatorApp.exe")
        );
        assert_eq!(super::manifest_executable(m, "None"), None);
    }
}
