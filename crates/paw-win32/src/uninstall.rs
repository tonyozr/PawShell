//! How to uninstall each app: programs by the uninstaller they registered
//! (what Settings lists as installed apps), Store apps by their package.
//!
//! Nothing says which registered program an app of the menu belongs to. It
//! is told by a web app's id, a Steam game's number, the folder the
//! program is in, or else the name. An app of which none of these is
//! certain has no entry: better no Uninstall than another program's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use paw_core::AppEntry;
use paw_core::catalog::{Removal, Remover};
use windows::ApplicationModel::PackageSignatureKind;
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::{ERROR_CANCELLED, ERROR_SUCCESS};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::core::{HSTRING, PWSTR};

use crate::apps::{self, Started};
use crate::from_wide;

/// A program as its installer registered it.
#[derive(Clone, Debug, Default)]
struct Registered {
    key: String,
    name: String,
    /// Where it is, in lower case.
    folder: Option<PathBuf>,
    program: String,
    arguments: String,
}

/// What uninstalls the apps, by target.
pub fn removals(
    apps: &[AppEntry],
    programs: &HashMap<PathBuf, Started>,
) -> HashMap<PathBuf, Removal> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let registered = registered();
    let packages = PackageManager::new().ok();
    let mut found = HashMap::new();
    for app in apps {
        let family = apps::folder_id(&app.target)
            .and_then(|id| id.split_once('!'))
            .map(|(family, _)| family)
            .filter(|f| f.rsplit_once('_').is_some_and(|(_, p)| p.len() == 13));
        let removal = match family {
            Some(family) => (packages.as_ref()).and_then(|p| of_package(p, family)),
            None => of_program(&app.name, programs.get(&app.target), &registered).map(|r| {
                let (program, arguments) = (r.program.clone(), r.arguments.clone());
                Removal {
                    name: r.name.clone(),
                    by: Remover::Program { program, arguments },
                }
            }),
        };
        if let Some(removal) = removal {
            found.insert(app.target.clone(), removal);
        }
    }
    found
}

/// Uninstalls. A program's uninstaller is only started; a package is gone
/// when this returns.
pub fn uninstall(removal: &Removal) -> anyhow::Result<()> {
    match &removal.by {
        Remover::Program { program, arguments } => {
            let started = crate::system::run(program, arguments);
            let declined = |err: &anyhow::Error| {
                err.downcast_ref::<windows::core::Error>()
                    .is_some_and(|e| e.code() == ERROR_CANCELLED.to_hresult())
            };
            match started {
                // Not allowed by the user when Windows asked.
                Err(err) if declined(&err) => Ok(()),
                started => started,
            }
        }
        Remover::Package(package) => {
            let result = PackageManager::new()?
                .RemovePackageAsync(&HSTRING::from(package))?
                .join()?;
            let code = result.ExtendedErrorCode()?;
            anyhow::ensure!(code.is_ok(), "{}", result.ErrorText()?);
            Ok(())
        }
    }
}

/// `None` for the ones that are part of Windows.
fn of_package(packages: &PackageManager, family: &str) -> Option<Removal> {
    let package = packages
        .FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family))
        .ok()?
        .into_iter()
        .next()?;
    if package.SignatureKind().ok()? == PackageSignatureKind::System {
        return None;
    }
    let id = package.Id().ok()?;
    let name = (package.DisplayName().ok())
        .filter(|n| !n.is_empty())
        .or_else(|| id.Name().ok())?;
    Some(Removal {
        name: name.to_string(),
        by: Remover::Package(id.FullName().ok()?.to_string()),
    })
}

fn of_program<'a>(
    name: &str,
    started: Option<&Started>,
    registered: &'a [Registered],
) -> Option<&'a Registered> {
    let (program, arguments) = started.map_or(("", ""), |(p, a)| (p.as_str(), a.as_str()));
    // A browser's web app: never the browser.
    if let Some(id) = option(arguments, "--app-id=") {
        let profile = option(arguments, "--profile-directory=");
        return registered.iter().find(|r| {
            let theirs = r.arguments.to_lowercase();
            option(&theirs, "--uninstall-app-id=") == Some(id)
                && option(&theirs, "--profile-directory=") == profile
        });
    }
    if let Some(number) = program.strip_prefix("steam://rungameid/") {
        let key = format!("Steam App {number}");
        return registered.iter().find(|r| r.key == key);
    }
    // One that starts another program (a sandbox, a launcher) is not to be
    // uninstalled for it.
    if arguments.contains(r":\") && arguments.contains(".exe") {
        return None;
    }
    let mut folder = Path::new(program).parent();
    while let Some(here) = folder {
        let mut there = registered
            .iter()
            .filter(|r| r.folder.as_deref() == Some(here));
        if let Some(first) = there.clone().next() {
            // Several in one folder: the one of that name.
            return match there.clone().count() {
                1 => Some(first),
                _ => there.find(|r| is_named(&r.name, name)),
            };
        }
        folder = here.parent();
    }
    let mut named = registered.iter().filter(|r| is_named(&r.name, name));
    named.next().filter(|_| named.next().is_none())
}

/// The value of an option on a command line, quoted or not.
fn option<'a>(arguments: &'a str, name: &str) -> Option<&'a str> {
    let rest = &arguments[arguments.find(name)? + name.len()..];
    match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next(),
        None => rest.split_whitespace().next(),
    }
}

/// Whether a program registered as `full` is the app `name`: the same, but
/// for a version after it (`7-Zip 22.01 (x64)`).
fn is_named(full: &str, name: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .replace(['(', ')', ','], " ")
            .split_whitespace()
            .map(String::from)
            .collect()
    };
    let (full, name) = (words(full), words(name));
    let is_version = |word: &String| {
        matches!(
            word.as_str(),
            "-" | "version" | "x64" | "x86" | "64-bit" | "32-bit" | "user"
        ) || word
            .strip_prefix('v')
            .unwrap_or(word)
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.')
    };
    !name.is_empty() && full.starts_with(&name) && full[name.len()..].iter().all(is_version)
}

/// The program and arguments of an uninstall command. Many leave out the
/// quotes around a path with spaces.
fn split_command(command: &str) -> Option<(String, String)> {
    let command = command.trim();
    let (program, arguments) = if let Some(quoted) = command.strip_prefix('"') {
        quoted.split_once('"')?
    } else {
        let lower = command.to_ascii_lowercase();
        let end = lower
            .match_indices(".exe")
            .map(|(at, exe)| at + exe.len())
            .find(|end| lower[*end..].chars().next().is_none_or(char::is_whitespace))
            .or_else(|| command.find(char::is_whitespace))
            .unwrap_or(command.len());
        command.split_at(end)
    };
    (!program.is_empty()).then(|| (program.to_string(), arguments.trim().to_string()))
}

/// The programs Settings lists, but for those that cannot be uninstalled.
fn registered() -> Vec<Registered> {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
    const KEY_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
    let general = general_folders();
    let mut found = Vec::new();
    for (root, path) in [
        (HKEY_CURRENT_USER, KEY),
        (HKEY_LOCAL_MACHINE, KEY),
        (HKEY_LOCAL_MACHINE, KEY_32),
    ] {
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) != ERROR_SUCCESS
            {
                continue;
            }
            for index in 0.. {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                let name_at = Some(PWSTR(name.as_mut_ptr()));
                if RegEnumKeyExW(key, index, name_at, &mut len, None, None, None, None)
                    != ERROR_SUCCESS
                {
                    break;
                }
                found.extend(read(key, from_wide(&name), &general));
            }
            let _ = RegCloseKey(key);
        }
    }
    found
}

fn read(root: HKEY, key: String, general: &[PathBuf]) -> Option<Registered> {
    let at = HSTRING::from(key.as_str());
    let text = |name: &str| -> Option<String> {
        let mut value = vec![0u16; 4096];
        let mut size = (value.len() * 2) as u32;
        let to = Some(value.as_mut_ptr().cast());
        let name = HSTRING::from(name);
        let read =
            unsafe { RegGetValueW(root, &at, &name, RRF_RT_REG_SZ, None, to, Some(&mut size)) };
        let text = (read == ERROR_SUCCESS).then(|| from_wide(&value))?;
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let flag = |name: &str| {
        let mut value = 0u32;
        let mut size = size_of::<u32>() as u32;
        let to = Some((&raw mut value).cast());
        let name = HSTRING::from(name);
        let read = unsafe {
            RegGetValueW(
                root,
                &at,
                &name,
                RRF_RT_REG_DWORD,
                None,
                to,
                Some(&mut size),
            )
        };
        read == ERROR_SUCCESS && value == 1
    };
    if flag("SystemComponent") || flag("NoRemove") || text("ParentKeyName").is_some() {
        return None;
    }
    let name = text("DisplayName")?;
    // Windows Installer's own command may offer to repair instead.
    let (program, arguments) = if flag("WindowsInstaller") && key.starts_with('{') {
        ("msiexec.exe".to_string(), format!("/x{key}"))
    } else {
        split_command(&text("UninstallString")?)?
    };
    let file = Path::new(&program);
    if file.is_absolute() && !file.is_file() {
        return None;
    }
    let parent = |file: String| Some(Path::new(&file).parent()?.to_path_buf());
    let folder = text("InstallLocation")
        .map(|folder| PathBuf::from(folder.trim_matches('"').trim_end_matches('\\')))
        .into_iter()
        .chain(text("DisplayIcon").and_then(|icon| {
            let file = icon
                .rsplit_once(',')
                .map_or(icon.as_str(), |(file, _)| file);
            parent(file.trim_matches('"').to_string())
        }))
        .chain(parent(program.clone()))
        .map(|folder| PathBuf::from(folder.to_string_lossy().to_lowercase()))
        .find(|folder| is_own(folder, general));
    Some(Registered {
        key,
        name,
        // Uninstalled by the program they run in: that one's folder.
        folder: folder.filter(|_| !arguments.contains("app-id=")),
        program,
        arguments,
    })
}

/// Whether a folder can be one program's.
fn is_own(folder: &Path, general: &[PathBuf]) -> bool {
    folder.is_absolute()
        && folder.parent().is_some()
        // The first is Windows' own, with all in it.
        && !general.first().is_some_and(|windows| folder.starts_with(windows))
        && !general.iter().any(|g| g == folder)
        && !folder.components().any(|c| c.as_os_str() == "package cache")
}

/// Folders of many programs, in lower case; Windows' first.
fn general_folders() -> Vec<PathBuf> {
    let var = |name: &str| std::env::var(name).ok().map(|v| v.to_lowercase());
    let mut out = vec![PathBuf::from(
        var("SystemRoot").unwrap_or_else(|| r"c:\windows".into()),
    )];
    for (name, inside) in [
        ("ProgramFiles", ["", "common files"].as_slice()),
        ("ProgramFiles(x86)", &["", "common files", "steam"]),
        ("ProgramData", &[""]),
        ("LOCALAPPDATA", &["", "programs"]),
        ("APPDATA", &[""]),
        ("USERPROFILE", &["", "desktop", "downloads", "documents"]),
    ] {
        if let Some(folder) = var(name) {
            out.extend(inside.iter().map(|i| match *i {
                "" => PathBuf::from(&folder),
                i => Path::new(&folder).join(i),
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, folder: &str, arguments: &str) -> Registered {
        Registered {
            key: name.into(),
            name: name.into(),
            folder: (!folder.is_empty()).then(|| folder.into()),
            program: "x.exe".into(),
            arguments: arguments.into(),
        }
    }

    #[test]
    fn finds_the_program_of_an_app() {
        let registered = [
            entry("Browser", r"c:\apps\browser", ""),
            entry(
                "Chat",
                "",
                "--profile-directory=Default --uninstall-app-id=abc",
            ),
            entry(
                "Chat",
                "",
                r#"--profile-directory="Profile 2" --uninstall-app-id=abc"#,
            ),
            entry("Kit Tools", r"c:\apps\kit", ""),
            entry("Kit Docs 2.1", r"c:\apps\kit", ""),
            entry("Steam App 570", r"c:\games\dota", ""),
            entry("Zip 22.01 (x64)", "", ""),
        ];
        let of = |name: &str, program: &str, arguments: &str| {
            let started = (program.to_string(), arguments.to_string());
            let found = of_program(name, Some(&started), &registered)?;
            registered.iter().position(|r| std::ptr::eq(r, found))
        };
        let browser = r"c:\apps\browser\app\browser.exe";
        assert_eq!(of("Browser", browser, ""), Some(0));
        let web = |profile| format!("--profile-directory={profile} --app-id=abc");
        assert_eq!(of("Chat", browser, &web("default")), Some(1));
        assert_eq!(of("Chat", browser, &web("\"profile 2\"")), Some(2));
        assert_eq!(of("Chat", browser, "--app-id=other"), None);
        // Two in one folder: by name, or not at all.
        assert_eq!(of("Kit Docs", r"c:\apps\kit\docs.exe", ""), Some(4));
        assert_eq!(of("Something", r"c:\apps\kit\some.exe", ""), None);
        assert_eq!(of("Dota", "steam://rungameid/570", ""), Some(5));
        assert_eq!(of("Zip", r"d:\zip\zip.exe", ""), Some(6));
        // Starts another program.
        assert_eq!(of("Boxed", browser, r"/box c:\other\other.exe"), None);
        // Two of that name.
        assert_eq!(of("Chat", r"d:\chat.exe", ""), None);
    }

    #[test]
    fn compares_names() {
        assert!(is_named("7-Zip 22.01 (x64)", "7-Zip"));
        assert!(is_named("Editor (User)", "Editor"));
        assert!(!is_named("Python 3.12 (64-bit)", "Python 3.10"));
        assert!(!is_named("Studio Tools", "Studio"));
        assert!(!is_named("Studio", "Studio Tools"));
    }

    #[test]
    fn splits_commands() {
        let split = |c| split_command(c).map(|(p, a)| format!("{p}|{a}"));
        let expected = |s: &str| Some(s.to_string());
        assert_eq!(split(r#""C:\a b\u.exe" /S"#), expected(r"C:\a b\u.exe|/S"));
        assert_eq!(split(r"C:\a b\u.exe /S x"), expected(r"C:\a b\u.exe|/S x"));
        assert_eq!(split(r"C:\a.exe.d\u.exe"), expected(r"C:\a.exe.d\u.exe|"));
        assert_eq!(split("rundll32 x,y"), expected("rundll32|x,y"));
        assert_eq!(split("  "), None);
    }

    #[test]
    fn knows_shared_folders() {
        let general = general_folders();
        assert!(is_own(Path::new(r"c:\program files\app"), &general));
        assert!(!is_own(Path::new(r"c:\"), &general));
        assert!(!is_own(&general[0].join("system32"), &general));
        assert!(!is_own(&general[1], &general));
    }
}
