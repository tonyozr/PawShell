//! Startup programs. Explorer starts them when it is the shell; without it,
//! the session (pawsession) must: the `Run` / `RunOnce` registry keys and
//! the Startup folders, honouring entries disabled in Task Manager's
//! Startup page (`Explorer\StartupApproved`).

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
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
}

pub enum Action {
    /// A registry `Run` command line.
    Command(String),
    /// A file in a Startup folder, opened like a double-click.
    Open(PathBuf),
    /// A `RunOnce` command line: its value is deleted before it runs.
    Once {
        machine: bool,
        value: String,
        command: String,
    },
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
            });
        }
    }
    for (root, machine) in [(HKEY_LOCAL_MACHINE, true), (HKEY_CURRENT_USER, false)] {
        for (value, command) in values(root, RUN_ONCE) {
            out.push(StartupItem {
                name: value.trim_start_matches(['!', '*']).to_string(),
                disabled: false,
                action: Action::Once {
                    machine,
                    value,
                    command,
                },
            });
        }
    }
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
            });
        }
    }
    out
}

/// Starts everything enabled. Returns how many programs were started.
pub fn run_all() -> usize {
    let mut started = 0;
    for item in items() {
        if item.disabled {
            log::info!("startup: {} is disabled", item.name);
            continue;
        }
        started += match item.action {
            Action::Command(command) => start_command(&item.name, &command),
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
                    start_command(&item.name, &command)
                } else {
                    false
                }
            }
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
    started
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
fn start_command(name: &str, command: &str) -> bool {
    let mut line: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    let result = unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &startup,
            &mut info,
        )
    };
    match result {
        Ok(()) => {
            log::info!("startup: {name}: {command}");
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
pub fn run_once_per_session() -> Option<usize> {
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
    Some(run_all())
}

fn session_id() -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut id = 0;
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut id);
    }
    id
}
