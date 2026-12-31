//! Installed applications: the Start menu's shortcut folders (per user and
//! for all users), merged into one tree.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use paw_core::AppEntry;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::core::{GUID, HSTRING, Interface, PWSTR};

/// The Start menu's folders: for all users, and the user's own.
fn menus() -> Vec<PathBuf> {
    ["ProgramData", "APPDATA"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|data| Path::new(&data).join(r"Microsoft\Windows\Start Menu"))
        .collect()
}

/// Everything in the Start menu, unmerged: see [`scan_menus`].
pub(crate) fn start_menu() -> Vec<AppEntry> {
    scan_menus(&menus())
}

/// What is in the menus' `Programs` folders, then what is beside those:
/// some installers put their shortcuts there. `Programs` itself is not a
/// folder of the result.
fn scan_menus(menus: &[PathBuf]) -> Vec<AppEntry> {
    const PROGRAMS: &str = "Programs";
    let mut out = Vec::new();
    for menu in menus {
        out.extend(scan(&menu.join(PROGRAMS), 0, None));
    }
    for menu in menus {
        out.extend(scan(menu, 0, Some(PROGRAMS)));
    }
    out
}

/// Every launchable app, flat and sorted: the shell's Apps folder (what
/// Start lists, Store apps included, with their display names). Each
/// target is `shell:AppsFolder\<id>`, which both `ShellExecute` and the
/// icon loader understand. Explorer is what keeps that folder up to date,
/// so without it newly installed apps are missing there: their Start menu
/// shortcuts are added. Falls back to the Start menu folders.
pub fn launchable() -> Vec<AppEntry> {
    launchable_with_programs().0
}

/// The same, and what the ones made from shortcuts start, by target.
pub(crate) fn launchable_with_programs() -> (Vec<AppEntry>, HashMap<PathBuf, Started>) {
    let mut programs = HashMap::new();
    let mut apps = match apps_folder() {
        Ok((mut apps, known)) if !apps.is_empty() => {
            keep_entries(&known);
            programs = known;
            let missing = missing_shortcuts(&apps, &mut programs);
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
    (apps, programs)
}

fn is_web_app(app: &AppEntry) -> bool {
    let target = app.target.to_string_lossy();
    target.contains("._crx_") || target.contains("MSEdge._")
}

/// What a shortcut starts: the program and its arguments, in lower case.
pub(crate) type Started = (String, String);

/// Start menu shortcuts to programs the Apps folder does not list, under
/// any name (`programs`: what its entries start; these are added).
fn missing_shortcuts(
    listed: &[AppEntry],
    programs: &mut HashMap<PathBuf, Started>,
) -> Vec<AppEntry> {
    let mut known: HashSet<Started> = programs.values().cloned().collect();
    let names: HashSet<String> = listed.iter().map(|a| a.name.to_lowercase()).collect();
    let mut shortcuts = Vec::new();
    flatten(start_menu(), &mut shortcuts);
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
                    && known.insert(what.clone())
                    && programs.insert(app.target.clone(), what).is_none()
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

pub(crate) fn started(item: &IShellItem2) -> Option<Started> {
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

pub(crate) fn shell_item(path: &Path) -> Option<IShellItem2> {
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

pub(crate) fn shown_name(path: &Path) -> Option<String> {
    let item = shell_item(path)?;
    let name = unsafe { take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?) };
    (!name.is_empty()).then_some(name)
}

/// Copies a string the shell allocated, and frees it.
pub(crate) unsafe fn take(text: PWSTR) -> String {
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
fn apps_folder() -> anyhow::Result<(Vec<AppEntry>, HashMap<PathBuf, Started>)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let folder: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from("shell:AppsFolder"), None)?;
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut out = Vec::new();
        let mut known = HashMap::new();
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
            let target = PathBuf::from(format!("shell:AppsFolder\\{id}"));
            let what = item.cast().ok().and_then(|item| started(&item));
            if is_gone(&id, what.as_ref().map(|(program, _)| Path::new(program))) {
                continue;
            }
            known.extend(what.map(|what| (target.clone(), what)));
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
                target,
                children: Vec::new(),
            });
        }
        Ok((out, known))
    }
}

/// Whether an Apps folder entry is of an app no longer installed: it is
/// Explorer that takes those out too.
fn is_gone(id: &str, program: Option<&Path>) -> bool {
    if let Some((family, _)) = id.split_once('!')
        && family.rsplit_once('_').is_some_and(|(_, p)| p.len() == 13)
    {
        return !has_package(family);
    }
    // Only when that is certain, and not on the network: that may take long.
    program.is_some_and(|p| {
        p.is_absolute()
            && !p.to_string_lossy().starts_with(r"\\")
            && matches!(p.try_exists(), Ok(false))
    })
}

/// Whether the user has a Store package of this family.
fn has_package(family: &str) -> bool {
    let (mut count, mut length) = (0, 0);
    let result = unsafe {
        GetPackagesByPackageFamily(&HSTRING::from(family), &mut count, None, &mut length, None)
    };
    // Told how many there are, without room for their names.
    count > 0 || !matches!(result, ERROR_SUCCESS | ERROR_INSUFFICIENT_BUFFER)
}

/// The application tree, sorted, with single-item folders flattened and
/// uninstallers, help files and similar clutter left out.
pub fn installed() -> Vec<AppEntry> {
    let mut all = Vec::new();
    merge(&mut all, start_menu());
    finish(all)
}

/// The apps in a folder and those in it, but for its folder `skip`.
fn scan(dir: &Path, depth: usize, skip: Option<&str>) -> Vec<AppEntry> {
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
            if depth < 3 && name != "Startup" && !skip.is_some_and(|s| name.eq_ignore_ascii_case(s))
            {
                let children = scan(&path, depth + 1, None);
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
    let exe = |p: PathBuf| (has_extension(&p, &["exe"]) && p.is_file()).then_some(p);
    // A desktop app's shortcut: where it points.
    if let Some(found) = shell_item(target)
        .and_then(|item| item_text(&item, &LINK_TARGET))
        .and_then(|p| exe(p.into()))
    {
        return Some(found);
    }
    let id = folder_id(target)?;
    // `{known folder}\rest`.
    if let Some(rest) = id.strip_prefix('{')
        && let Some((guid, path)) = rest.split_once("}\\")
        && let Ok(guid) = GUID::try_from(guid)
        && let Some(found) = known_folder(&guid).and_then(|f| exe(f.join(path)))
    {
        return Some(found);
    }
    packaged_executable(id)
}

/// The ids a program without one of its own goes by: those of its entries in
/// the Apps folder, and the ones Windows makes of its path.
pub(crate) fn ids_of_program(exe: &Path) -> Vec<String> {
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramFilesX64, FOLDERID_ProgramFilesX86, FOLDERID_System, FOLDERID_Windows,
    };
    let path = exe.to_string_lossy();
    if in_package(&path).is_some() {
        return packaged_id(&path).into_iter().collect();
    }
    let mut ids: Vec<String> = (entries_by_program().iter())
        .filter(|(program, _)| program.eq_ignore_ascii_case(&path))
        .map(|(_, id)| id.clone())
        .collect();
    let folders = [
        FOLDERID_ProgramFilesX64,
        FOLDERID_ProgramFilesX86,
        FOLDERID_System,
        FOLDERID_Windows,
    ];
    ids.extend(folders.iter().find_map(|guid| {
        let folder = known_folder(guid)?;
        let rest = exe.strip_prefix(folder).ok()?;
        Some(format!("{{{guid:?}}}\\{}", rest.display()))
    }));
    ids.push(path.into_owned());
    ids
}

/// The app of a Store app's package (`<family>!<app>`) a program is.
fn packaged_id(program: &str) -> Option<String> {
    let (family, rest) = in_package(program)?;
    let manifest = std::fs::read_to_string(package_path(&family)?.join("AppxManifest.xml")).ok()?;
    let app = manifest_app_of(&manifest, rest)?;
    Some(format!("{family}!{app}"))
}

/// The id of the first app of a package manifest that a program is.
fn manifest_app_of(manifest: &str, program: &str) -> Option<String> {
    manifest.split("<Application ").skip(1).find_map(|app| {
        let tag = &app[..app.find('>')?];
        // The first attribute has nothing before it here.
        let tag = format!(" {tag}");
        let runs = attribute(&tag, "Executable")?.replace('/', "\\");
        (runs.eq_ignore_ascii_case(program)).then(|| attribute(&tag, "Id"))?
    })
}

type Entries = Arc<Vec<(String, String)>>;

/// Programs and the ids of their Apps folder entries, without those that are
/// an app inside the program; as they were when that was last read.
static ENTRIES: Mutex<Option<Entries>> = Mutex::new(None);

fn entries_by_program() -> Entries {
    let known = ENTRIES.lock().unwrap().clone();
    known.unwrap_or_else(|| {
        // Seldom: the list of apps is read as the shell starts.
        let known = apps_folder().map(|(_, known)| known).unwrap_or_default();
        keep_entries(&known)
    })
}

fn keep_entries(known: &HashMap<PathBuf, Started>) -> Entries {
    let entries = (known.iter())
        .filter(|(_, (_, arguments))| !names_app(arguments))
        .filter_map(|(target, (program, _))| Some((program.clone(), folder_id(target)?.into())))
        .collect();
    let entries = Arc::new(entries);
    *ENTRIES.lock().unwrap() = Some(Arc::clone(&entries));
    entries
}

/// The executable of a Store app (`<family>!<app>`), from its package.
pub(crate) fn packaged_executable(id: &str) -> Option<PathBuf> {
    let (family, app) = id.split_once('!')?;
    let dir = package_path(family)?;
    let manifest = std::fs::read_to_string(dir.join("AppxManifest.xml")).ok()?;
    let program = dir.join(manifest_executable(&manifest, app)?);
    (has_extension(&program, &["exe"]) && program.is_file()).then_some(program)
}

/// The id of an Apps folder entry that is one of the apps inside a program
/// (a web app of Chrome's, an artifact of Claude's): the program does not
/// tell which.
pub fn hosted_id(target: &Path) -> Option<&str> {
    let id = folder_id(target)?;
    let arguments = item_text(&shell_item(target)?, &LINK_ARGUMENTS)?;
    names_app(&arguments).then_some(id)
}

/// The name of such an entry; `None` for others. Remembered, as this is asked
/// of windows over and over: that there is none only for a while, as an app
/// may have been installed just now.
pub(crate) fn hosted_name(target: &Path) -> Option<String> {
    const FORGET: Duration = Duration::from_secs(30);
    type Known = HashMap<PathBuf, (Instant, Option<String>)>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    if let Some((at, name)) = KNOWN.lock().unwrap().get_or_insert_default().get(target)
        && (name.is_some() || at.elapsed() < FORGET)
    {
        return name.clone();
    }
    // Not under the lock: the system may take its time.
    let name = hosted_id(target).and_then(|_| shown_name(target));
    (KNOWN.lock().unwrap().get_or_insert_default())
        .insert(target.to_path_buf(), (Instant::now(), name.clone()));
    name
}

/// Whether arguments say which app to start: `--app-id=…`,
/// `--artifact-app=…`. Others only say how (`--profile-directory=…`).
pub(crate) fn names_app(arguments: &str) -> bool {
    arguments
        .split_whitespace()
        .filter_map(|a| a.strip_prefix("--")?.split_once('='))
        .any(|(option, _)| option.split('-').any(|word| word == "app"))
}

/// The folder of a Store app's package.
pub fn package_folder(target: &Path) -> Option<PathBuf> {
    let (family, _) = folder_id(target)?.split_once('!')?;
    package_path(family)
}

/// The id of an Apps folder entry (`shell:AppsFolder\<id>`).
pub fn folder_id(target: &Path) -> Option<&str> {
    let text = target.to_str()?;
    text.strip_prefix("shell:AppsFolder\\")
        .or_else(|| text.strip_prefix("shell:appsfolder\\"))
}

pub(crate) fn known_folder(guid: &GUID) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
    let path = unsafe { take(SHGetKnownFolderPath(guid, KNOWN_FOLDER_FLAG(0), None).ok()?) };
    Some(path.into())
}

/// Where a Store app's program is now, if it is no longer at `path`: every
/// update moves it to a new folder, named after the version.
pub fn moved_program(path: &Path) -> Option<PathBuf> {
    let (family, rest) = in_package(path.to_str()?)?;
    if path.exists() {
        return None;
    }
    let now = package_path(&family)?.join(rest);
    now.is_file().then_some(now)
}

/// The package family of a program in a package's folder, and the rest of
/// its path: `…\windowsapps\some.app_1.2_x64__hash\app.exe` is `app.exe` of
/// `some.app_hash`.
pub(crate) fn in_package(program: &str) -> Option<(String, &str)> {
    const PARENT: &str = r"\windowsapps\";
    let at = program.to_ascii_lowercase().find(PARENT)? + PARENT.len();
    let (package, rest) = program[at..].split_once('\\')?;
    let (name, _) = package.split_once('_')?;
    let (_, hash) = package.rsplit_once('_')?;
    Some((format!("{name}_{hash}"), rest))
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
    attribute(manifest_app(manifest, app)?, "Executable").map(|e| e.replace('/', "\\"))
}

/// Whether an app in a package manifest is a desktop program, not one whose
/// life the system runs (those name a class of theirs as `EntryPoint`).
pub(crate) fn manifest_is_desktop(manifest: &str, app: &str) -> bool {
    manifest_app(manifest, app)
        .and_then(|of| attribute(&of[..of.find('>').unwrap_or(of.len())], "EntryPoint"))
        .is_none_or(|entry| entry.eq_ignore_ascii_case("Windows.FullTrustApplication"))
}

/// The small logo of an app in a package manifest, as it is named there.
pub(crate) fn manifest_logo(manifest: &str, app: &str) -> Option<String> {
    attribute(manifest_app(manifest, app)?, "Square44x44Logo").map(|e| e.replace('/', "\\"))
}

/// The part of a package manifest that is about one of its apps.
fn manifest_app<'a>(manifest: &'a str, app: &str) -> Option<&'a str> {
    let mut rest = manifest;
    while let Some(start) = rest.find("<Application ") {
        rest = &rest[start..];
        let tag = &rest[..rest.find('>')?];
        if attribute(tag, "Id").as_deref() == Some(app) {
            return Some(&rest[..rest.find("</Application>").unwrap_or(tag.len())]);
        }
        rest = &rest[tag.len()..];
    }
    None
}

/// The first attribute of this name.
fn attribute(xml: &str, name: &str) -> Option<String> {
    let at = xml
        .match_indices(&format!("{name}=\""))
        .find(|(at, _)| xml[..*at].ends_with(char::is_whitespace))?
        .0
        + name.len()
        + 2;
    let end = xml[at..].find('"')?;
    Some(xml[at..at + end].to_string())
}

#[cfg(test)]
mod tests {
    use super::names_app;

    #[test]
    fn finds_the_app_of_a_package_a_program_is() {
        let manifest = r#"<Applications>
            <Application Id="Tool" Executable="app/tool.exe"></Application>
            <Application Id="App" Executable="app\Main.exe" EntryPoint="x"></Application>"#;
        let of = |program| super::manifest_app_of(manifest, program);
        assert_eq!(of(r"app\main.exe").as_deref(), Some("App"));
        assert_eq!(of(r"app\tool.exe").as_deref(), Some("Tool"));
        assert_eq!(of("other.exe"), None);
    }

    #[test]
    fn tells_desktop_programs_in_packages() {
        let m = r#"<Application Id="App" Executable="WinStore.App.exe" EntryPoint="WinStore.App">
            <Extension EntryPoint="Windows.FullTrustApplication" /></Application>
            <Application Id="Files" Executable="Files.exe" EntryPoint="Windows.FullTrustApplication">
            </Application><Application Id="New" Executable="new.exe" uap10:TrustLevel="mediumIL">
            <Extension EntryPoint="New.Task" /></Application>"#;
        assert!(!super::manifest_is_desktop(m, "App"));
        assert!(super::manifest_is_desktop(m, "Files"));
        assert!(super::manifest_is_desktop(m, "New"));
    }

    #[test]
    fn some_arguments_name_the_app() {
        assert!(names_app(" --profile-directory=Default --app-id=agim"));
        assert!(names_app("--artifact-app=16a0"));
        for args in [
            "",
            "-Console",
            "--source-shortcut-location=start-menu",
            "--disable-features=msHubAppsSidebarRetirement",
        ] {
            assert!(!names_app(args), "{args}");
        }
    }

    #[test]
    fn finds_shortcuts_beside_programs() {
        let dir = std::env::temp_dir().join(format!("paw-start-menu-{}", std::process::id()));
        let menus = [dir.join("all"), dir.join("own")];
        for file in [
            r"all\Loose.lnk",
            r"all\Kit\Beside.lnk",
            r"own\Programs\Usual.lnk",
            r"own\Programs\Kit\Programs\Deep.lnk",
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let found = super::scan_menus(&menus);
        std::fs::remove_dir_all(&dir).unwrap();

        let mut top: Vec<_> = found.iter().map(|e| e.name.as_str()).collect();
        top[..2].sort();
        top[2..].sort();
        // `Programs` first, and not as a folder.
        assert_eq!(top, ["Kit", "Usual", "Kit", "Loose"]);
        let mut flat = Vec::new();
        super::flatten(found, &mut flat);
        let mut names: Vec<_> = flat.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["Beside", "Deep", "Loose", "Usual"]);
    }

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
    fn follows_updated_packages() {
        let old = r"C:\Program Files\WindowsApps\Some.App_1.2.0.0_x64__0123456789abc\app\x.exe";
        assert_eq!(
            super::in_package(old),
            Some(("Some.App_0123456789abc".into(), r"app\x.exe"))
        );
        assert_eq!(super::in_package(r"C:\Program Files\x\x.exe"), None);
        // One that is not installed is nowhere.
        assert_eq!(super::moved_program(std::path::Path::new(old)), None);
    }

    #[test]
    fn tells_apps_that_are_gone() {
        let here = std::env::current_exe().unwrap();
        assert!(!super::is_gone("Some.App", Some(&here)));
        assert!(super::is_gone(
            "Some.App",
            Some(&here.with_extension("gone"))
        ));
        // Nothing known, or on the network: kept.
        assert!(!super::is_gone("Some.App", None));
        assert!(!super::is_gone(
            "x",
            Some(std::path::Path::new(r"\\server\share\x.exe"))
        ));
        assert!(super::is_gone("No.Such.App_0123456789abc!App", None));
    }

    #[test]
    #[ignore = "reads this computer's Start menu"]
    fn lists_missing_shortcuts() {
        let start = std::time::Instant::now();
        let (listed, mut known) = super::apps_folder().unwrap();
        let folder = start.elapsed();
        for app in super::missing_shortcuts(&listed, &mut known) {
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
