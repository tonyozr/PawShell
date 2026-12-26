//! Startup programs. Explorer starts them when it is the shell; without it,
//! the session (pawsession) must: the `Run` / `RunOnce` registry keys and
//! the Startup folders, honouring entries disabled in Task Manager's
//! Startup page (`Explorer\StartupApproved`).

mod priority;

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_SUSPENDED, CreateProcessW, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
};
use windows::core::{HSTRING, PWSTR};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

/// One thing to start at sign-in.
pub struct StartupItem {
    pub name: String,
    pub action: Action,
    /// Disabled in Task Manager's Startup page.
    pub disabled: bool,
    /// Where it is set, to turn it off or on there.
    source: Source,
}

#[derive(Clone)]
enum Source {
    /// A `Run` value: its root and its list under `StartupApproved`.
    Run {
        root: HKEY,
        approved: &'static str,
    },
    /// A file in a Startup folder.
    Folder {
        root: HKEY,
    },
    /// A Store app's task: its state key.
    Task {
        key: String,
    },
    Once,
}

pub enum Action {
    /// A registry `Run` command line.
    Command(String),
    /// A file in a Startup folder, opened like a double-click.
    Open(PathBuf),
    /// A Store app's startup task.
    Package {
        /// The app, `<family>!<app>`.
        app: String,
        /// What the task runs, when that is not simply the app.
        program: Option<TaskProgram>,
    },
    /// A `RunOnce` command line: its value is deleted before it runs.
    Once {
        machine: bool,
        value: String,
        command: String,
    },
}

/// The program a startup task names in the manifest. Often a small starter
/// that opens the app in the background (Hue Sync's adds `-silent`), so
/// starting the app instead would show its window.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskProgram {
    /// Relative to the package.
    pub executable: String,
    pub parameters: String,
}

/// Everything set to start at sign-in, without starting anything.
pub fn items() -> Vec<StartupItem> {
    let mut out = Vec::new();
    for (root, key, approved) in [
        (HKEY_LOCAL_MACHINE, RUN, "Run"),
        (HKEY_LOCAL_MACHINE, RUN32, "Run32"),
        (HKEY_CURRENT_USER, RUN, "Run"),
    ] {
        for (name, command) in values(root, key) {
            out.push(StartupItem {
                disabled: is_disabled(root, approved, &name),
                name,
                action: Action::Command(command),
                source: Source::Run { root, approved },
            });
        }
    }
    for (root, machine) in [(HKEY_LOCAL_MACHINE, true), (HKEY_CURRENT_USER, false)] {
        for (value, command) in values(root, RUN_ONCE) {
            out.push(StartupItem {
                name: value.trim_start_matches(['!', '*']).to_string(),
                disabled: false,
                source: Source::Once,
                action: Action::Once {
                    machine,
                    value,
                    command,
                },
            });
        }
    }
    out.extend(package_tasks());
    for (folder, root) in startup_folders() {
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            out.push(StartupItem {
                disabled: is_disabled(root, "StartupFolder", &file),
                name: file,
                action: Action::Open(path),
                source: Source::Folder { root },
            });
        }
    }
    out
}

/// Starts everything enabled, but for the programs `blocked` (their file
/// names, as `steam.exe`: the shell's own "never at login"). Returns how
/// many programs were started.
///
/// With `low_priority`, programs started from a command line (the `Run`
/// keys) get a lowered priority, and the normal one back once they stop
/// using the processor. Programs opened through the shell (Startup folder
/// shortcuts, Store apps) keep the normal priority.
pub fn run_all(blocked: &[String], low_priority: bool) -> usize {
    let mut group = if low_priority {
        priority::Group::new()
    } else {
        None
    };
    let mut started = 0;
    for item in items() {
        if item.disabled {
            log::info!("startup: {} is disabled", item.name);
            continue;
        }
        if let Some(exe) = item.program()
            && is_blocked(&exe, blocked)
        {
            log::info!(
                "startup: {} is blocked in PawShell ({})",
                item.name,
                exe.display()
            );
            continue;
        }
        started += match item.action {
            Action::Command(command) => start_command(&item.name, &command, group.as_mut()),
            Action::Once {
                machine,
                value,
                command,
            } => {
                let root = if machine {
                    HKEY_LOCAL_MACHINE
                } else {
                    HKEY_CURRENT_USER
                };
                // Removing it from HKLM needs admin rights; Explorer has
                // the same limit, so skip what we cannot remove rather than
                // running it every sign-in.
                if delete_value(root, RUN_ONCE, &value) {
                    start_command(&item.name, &command, group.as_mut())
                } else {
                    false
                }
            }
            Action::Package { app, program } => start_package(&app, program.as_ref()),
            Action::Open(path) => match crate::system::launch(&path.to_string_lossy(), &[]) {
                Ok(()) => {
                    log::info!("startup: {}", path.display());
                    true
                }
                Err(err) => {
                    log::warn!("startup: {}: {err:#}", path.display());
                    false
                }
            },
        } as usize;
    }
    if let Some(group) = group
        && started > 0
    {
        group.restore_when_quiet();
    }
    started
}

/// Where Windows keeps the state of Store apps' startup tasks: a key per
/// package family, a key per task, its `State` (Task Manager's switch).
const PACKAGE_TASKS: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

/// Store apps set to start at sign-in (`windows.startupTask`), which
/// Explorer starts. Only those the user (or the app, with their consent)
/// turned on: they have a state, enabled or enabled by policy.
fn package_tasks() -> Vec<StartupItem> {
    let mut out = Vec::new();
    for family in subkeys(HKEY_CURRENT_USER, PACKAGE_TASKS) {
        let family_key = format!(r"{PACKAGE_TASKS}\{family}");
        for task in subkeys(HKEY_CURRENT_USER, &family_key) {
            let Some(state) = dword(HKEY_CURRENT_USER, &format!(r"{family_key}\{task}"), "State")
            else {
                continue;
            };
            // 0 disabled, 1 disabled by the user, 2 enabled, 3 disabled
            // by policy, 4 enabled by policy.
            let disabled = !matches!(state, 2 | 4);
            let Some((app, program)) = task_app(&family, &task) else {
                continue;
            };
            out.push(StartupItem {
                name: format!("{family} ({task})"),
                action: Action::Package {
                    app: format!("{family}!{app}"),
                    program,
                },
                disabled,
                source: Source::Task {
                    key: format!(r"{family_key}\{task}"),
                },
            });
        }
    }
    out
}

/// Starts a Store app's task: its own program if it has one, else the app.
pub fn start_package(app: &str, program: Option<&TaskProgram>) -> bool {
    if let Some(program) = program {
        let TaskProgram {
            executable,
            parameters,
        } = program;
        match crate::system::activate_program(app, executable, parameters) {
            Ok(()) => {
                log::info!("startup: {app}: {executable} {parameters}");
                return true;
            }
            Err(err) => log::warn!("startup: {app}: {executable}: {err}; starting the app"),
        }
    }
    match crate::system::launch(&format!("shell:AppsFolder\\{app}"), &[]) {
        Ok(()) => {
            log::info!("startup: {app}");
            true
        }
        Err(err) => {
            log::warn!("startup: {app}: {err:#}");
            false
        }
    }
}

/// The application of a package whose manifest declares the startup task,
/// and what the task runs.
fn task_app(family: &str, task: &str) -> Option<(String, Option<TaskProgram>)> {
    let dir = crate::apps::package_path(family)?;
    let manifest = std::fs::read_to_string(dir.join("AppxManifest.xml")).ok()?;
    manifest_task(&manifest, task)
}

fn manifest_task(manifest: &str, task: &str) -> Option<(String, Option<TaskProgram>)> {
    let at = manifest.find(&format!("TaskId=\"{task}\""))?;
    let start = manifest[..at].rfind("<Application ")?;
    let app = &manifest[start..start + manifest[start..].find('>')?];
    let id = attribute(app, "Id")?;
    // `<uap5:Extension …>`, right around the task.
    let start = start + manifest[start..at].rfind("Extension ")?;
    let extension = &manifest[start..start + manifest[start..].find('>')?];
    let own = attribute(app, "Executable");
    let executable = attribute(extension, "Executable").or_else(|| own.clone());
    let parameters = attribute(extension, "Parameters").unwrap_or_default();
    let program = executable
        .filter(|exe| {
            !parameters.is_empty() || !own.is_some_and(|own| own.eq_ignore_ascii_case(exe))
        })
        .map(|executable| TaskProgram {
            executable,
            parameters,
        });
    Some((id, program))
}

/// An attribute of an XML tag, whatever its namespace prefix.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=\"");
    let (at, _) = tag
        .match_indices(&pattern)
        .find(|(at, _)| tag[..*at].ends_with(|c: char| c.is_ascii_whitespace() || c == ':'))?;
    let value = tag[at + pattern.len()..].split('"').next()?;
    Some(
        value
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&"),
    )
}

fn subkeys(root: HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for index in 0.. {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            ) != ERROR_SUCCESS
            {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn dword(root: HKEY, path: &str, name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut len = 4u32;
    let status = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(path),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    (status == ERROR_SUCCESS).then_some(value)
}

fn startup_folders() -> Vec<(PathBuf, HKEY)> {
    let mut out = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        out.push((
            Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs\Startup"),
            HKEY_CURRENT_USER,
        ));
    }
    if let Ok(data) = std::env::var("ProgramData") {
        out.push((
            Path::new(&data).join(r"Microsoft\Windows\Start Menu\Programs\StartUp"),
            HKEY_LOCAL_MACHINE,
        ));
    }
    out
}

/// String values of a key, environment variables expanded.
fn values(root: HKEY, path: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return out;
        }
        for index in 0.. {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let mut data = vec![0u8; 8192];
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            let status = RegEnumValueW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut kind as *mut u32),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            );
            if status != ERROR_SUCCESS {
                break;
            }
            if kind != REG_SZ.0 && kind != REG_EXPAND_SZ.0 {
                continue;
            }
            let wide: Vec<u16> = data[..data_len as usize]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let command = expand(&crate::from_wide(&wide));
            let name = String::from_utf16_lossy(&name[..name_len as usize]);
            if !command.trim().is_empty() {
                out.push((name, command));
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn delete_value(root: HKEY, path: &str, name: &str) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_SET_VALUE, &mut key) != ERROR_SUCCESS
        {
            return false;
        }
        let ok = RegDeleteValueW(key, &HSTRING::from(name)) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        ok
    }
}

/// Task Manager stores a 12-byte value per entry; an odd first byte
/// (0x03, 0x01) means disabled.
fn is_disabled(root: HKEY, list: &str, name: &str) -> bool {
    let mut data = [0u8; 16];
    let mut len = data.len() as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(format!(r"{APPROVED}\{list}")),
            &HSTRING::from(name),
            RRF_RT_REG_BINARY,
            None,
            Some(data.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    };
    status == ERROR_SUCCESS && len > 0 && data[0] & 1 == 1
}

fn expand(text: &str) -> String {
    let source = HSTRING::from(text);
    let mut buf = vec![0u16; 4096];
    let n = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return text.to_string();
    }
    crate::from_wide(&buf)
}

/// Runs a registry command line as-is (they are full command lines, often
/// with quoted paths and arguments).
fn start_command(name: &str, command: &str, group: Option<&mut priority::Group>) -> bool {
    let mut line: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // Suspended, so it joins the group before it can start anything itself.
    let flags = if group.is_some() {
        BELOW_NORMAL_PRIORITY_CLASS | CREATE_SUSPENDED
    } else {
        PROCESS_CREATION_FLAGS(0)
    };
    let result = unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            None,
            &startup,
            &mut info,
        )
    };
    match result {
        Ok(()) => {
            log::info!("startup: {name}: {command}");
            if let Some(group) = group {
                group.adopt(info.hProcess, info.dwProcessId);
                unsafe {
                    ResumeThread(info.hThread);
                }
            }
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(info.hProcess);
                let _ = windows::Win32::Foundation::CloseHandle(info.hThread);
            }
            true
        }
        Err(err) => {
            // Not a plain command line (e.g. a document): let the shell
            // association handle it.
            match crate::system::launch(command, &[]) {
                Ok(()) => true,
                Err(_) => {
                    log::warn!("startup: {name}: {command}: {err}");
                    false
                }
            }
        }
    }
}

/// Starts the startup programs unless they already ran in this sign-in
/// session (by us or by Explorer); returns how many were started, or `None`
/// when they had already run.
///
/// Explorer keeps that mark as a volatile registry key, gone at sign-out:
/// `Explorer\SessionInfo\<session>\StartupHasBeenRun`. We read and set the
/// same key, so Explorer started later (the dock's Files) does not run them
/// a second time either.
pub fn run_once_per_session(blocked: &[String], low_priority: bool) -> Option<usize> {
    let key = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{}\StartupHasBeenRun",
        session_id()
    );
    let key = HSTRING::from(key);
    let mut handle = HKEY::default();
    let mut disposition = REG_CREATE_KEY_DISPOSITION::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &key,
            None,
            None,
            REG_OPTION_VOLATILE,
            KEY_READ,
            None,
            &mut handle,
            Some(&mut disposition),
        )
    };
    if status == ERROR_SUCCESS {
        unsafe {
            let _ = RegCloseKey(handle);
        }
        if disposition == REG_OPENED_EXISTING_KEY {
            log::info!("startup programs already ran in this session");
            return None;
        }
    } else {
        log::warn!("cannot mark startup as run: {status:?}");
    }
    Some(run_all(blocked, low_priority))
}

fn session_id() -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut id = 0;
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut id);
    }
    id
}

fn is_blocked(exe: &Path, blocked: &[String]) -> bool {
    let name = program_name(exe);
    blocked.iter().any(|b| b.eq_ignore_ascii_case(&name))
}

/// How a program is named in the shell's lists: its file name, lowercase.
pub fn program_name(exe: &Path) -> String {
    exe.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

impl StartupItem {
    /// The program it starts.
    pub fn program(&self) -> Option<PathBuf> {
        match &self.action {
            Action::Command(command) | Action::Once { command, .. } => command_program(command),
            Action::Open(path) => {
                let is_link = path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
                if is_link {
                    link_target(path)
                } else {
                    Some(path.clone())
                }
            }
            Action::Package { app, .. } => {
                let (family, app) = app.split_once('!')?;
                let dir = crate::apps::package_path(family)?;
                let manifest = std::fs::read_to_string(dir.join("AppxManifest.xml")).ok()?;
                Some(dir.join(crate::apps::manifest_executable(&manifest, app)?))
            }
        }
    }

    fn starts(&self, exe: &Path) -> bool {
        self.program()
            .is_some_and(|p| program_name(&p) == program_name(exe))
    }
}

/// Whether the program is set to start at sign-in (enabled somewhere).
pub fn opens_at_login(exe: &Path) -> bool {
    items().iter().any(|i| !i.disabled && i.starts(exe))
}

/// Sets the program to start at sign-in, or not, the system's way: on,
/// what was turned off is turned back on, else a shortcut is made in the
/// user's Startup folder; off, its entries are turned off (as in Task
/// Manager) and our shortcut is removed. What needs an administrator
/// (set for all users) cannot be turned off: an error says so.
pub fn set_opens_at_login(exe: &Path, args: &[String], name: &str, on: bool) -> anyhow::Result<()> {
    let matching: Vec<StartupItem> = items().into_iter().filter(|i| i.starts(exe)).collect();
    if on {
        let mut enabled = matching.iter().any(|i| !i.disabled);
        for item in matching.iter().filter(|i| i.disabled) {
            enabled |= set_enabled(item, true);
        }
        if !enabled {
            make_link(exe, args, name)?;
        }
        return Ok(());
    }
    let mut stuck = Vec::new();
    for item in matching.iter().filter(|i| !i.disabled) {
        if !set_enabled(item, false) {
            stuck.push(item.name.clone());
        }
    }
    anyhow::ensure!(
        stuck.is_empty(),
        "set to start for all users, which needs an administrator: {}",
        stuck.join(", ")
    );
    Ok(())
}

/// Turns one entry on or off where it is set. Whether that worked.
fn set_enabled(item: &StartupItem, on: bool) -> bool {
    match &item.source {
        Source::Run { root, approved } => set_approved(*root, approved, &item.name, on),
        Source::Folder { root } => {
            // Ours (the user's own folder): removed when off.
            if !on
                && *root == HKEY_CURRENT_USER
                && let Action::Open(path) = &item.action
            {
                return std::fs::remove_file(path).is_ok();
            }
            set_approved(*root, "StartupFolder", &item.name, on)
        }
        Source::Task { key } => set_dword(HKEY_CURRENT_USER, key, "State", if on { 2 } else { 1 }),
        Source::Once => false,
    }
}

/// Task Manager's switch: 12 bytes, 2 (on) or 3 (off), then when.
fn set_approved(root: HKEY, list: &str, name: &str, on: bool) -> bool {
    let mut data = [0u8; 12];
    data[0] = if on { 2 } else { 3 };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 / 100 + 116_444_736_000_000_000)
        .unwrap_or(0);
    data[4..].copy_from_slice(&now.to_le_bytes());
    set_value(
        root,
        &format!(r"{APPROVED}\{list}"),
        name,
        REG_BINARY,
        &data,
    )
}

fn set_dword(root: HKEY, path: &str, name: &str, value: u32) -> bool {
    set_value(root, path, name, REG_DWORD, &value.to_le_bytes())
}

fn set_value(root: HKEY, path: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(
            root,
            &HSTRING::from(path),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let ok = RegSetValueExW(key, &HSTRING::from(name), None, kind, Some(data)) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        ok
    }
}

/// A shortcut to the program in the user's Startup folder.
fn make_link(exe: &Path, args: &[String], name: &str) -> anyhow::Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface as _;
    let (folder, _) = startup_folders()
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("no Startup folder"))?;
    std::fs::create_dir_all(&folder)?;
    let clean: String = name
        .chars()
        .map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c })
        .collect();
    let path = folder.join(format!("{clean}.lnk"));
    let arguments = args
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        link.SetArguments(&HSTRING::from(arguments))?;
        if let Some(dir) = exe.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        link.cast::<IPersistFile>()?
            .Save(&HSTRING::from(path.as_os_str()), true)?;
    }
    log::info!("startup: made {}", path.display());
    Ok(())
}

/// Where a shortcut leads.
fn link_target(path: &Path) -> Option<PathBuf> {
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface as _;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>()
            .ok()?
            .Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        let mut target = [0u16; 1024];
        let mut find = WIN32_FIND_DATAW::default();
        link.GetPath(&mut target, &mut find, 0).ok()?;
        let target = crate::from_wide(&target);
        (!target.is_empty()).then(|| PathBuf::from(target))
    }
}

/// The program of a command line. Unquoted paths with spaces
/// (`C:\Program Files\App\app.exe -x`) are read as Windows reads them:
/// the shortest start that names a file.
fn command_program(command: &str) -> Option<PathBuf> {
    let first = crate::system::split_command_line(command)
        .into_iter()
        .next()?;
    if command.trim_start().starts_with('"') || Path::new(&first).is_file() {
        return Some(PathBuf::from(first));
    }
    let mut end = 0;
    for part in command.trim().split(' ') {
        end += part.len();
        let candidate = command.trim()[..end].trim();
        for path in [
            PathBuf::from(candidate),
            PathBuf::from(format!("{candidate}.exe")),
        ] {
            if path.is_file() {
                return Some(path);
            }
        }
        end += 1;
    }
    Some(PathBuf::from(first))
}

#[cfg(test)]
mod tests {
    use super::{TaskProgram, manifest_task};

    fn manifest(extension: &str) -> String {
        format!(
            r#"<Application Id="Other" Executable="Other.exe"></Application>
            <Application Id="App" Executable="App.exe"><Extensions>
            <uap:Extension Category="windows.protocol" Executable="No.exe"/>
            <uap5:Extension Category="windows.startupTask" {extension}>
            <uap5:StartupTask TaskId="Task" Enabled="false"/>
            </uap5:Extension></Extensions></Application>"#
        )
    }

    fn program(extension: &str) -> Option<TaskProgram> {
        let (app, program) = manifest_task(&manifest(extension), "Task").unwrap();
        assert_eq!(app, "App");
        program
    }

    #[test]
    fn startup_tasks_name_their_program() {
        let task = |executable: &str, parameters: &str| {
            Some(TaskProgram {
                executable: executable.into(),
                parameters: parameters.into(),
            })
        };
        assert_eq!(
            program(r#"Executable="Starter.exe""#),
            task("Starter.exe", "")
        );
        assert_eq!(
            program(r#"Executable="App.exe" uap11:Parameters="--at &quot;login&quot;""#),
            task("App.exe", r#"--at "login""#)
        );
        // Just the app: started as any app.
        assert_eq!(program(r#"Executable="App.exe""#), None);
        assert_eq!(program(r#"EntryPoint="App.Main""#), None);
        assert!(manifest_task(&manifest(""), "Missing").is_none());
    }
}
