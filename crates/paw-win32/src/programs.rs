//! Programs that run without windows to show: whether they do, and
//! quitting them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_BASIC_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::{SHGFI_EXETYPE, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, PostMessageW, WM_CLOSE};
use windows::core::{BOOL, HSTRING, Owned};

use crate::{apps, from_wide, process, tracker};

/// A program asked to close has this long to do it.
const CLOSES_IN: Duration = Duration::from_secs(4);

/// Whether a process of this program means that the app runs. Not so for
/// Explorer (it may be the shell, or a part of it), nor for console programs
/// (the ones running are mostly somebody's tools, and their windows are the
/// terminal's).
pub fn tells(program: &Path) -> bool {
    let explorer = program
        .file_name()
        .is_none_or(|n| n.eq_ignore_ascii_case("explorer.exe"));
    !explorer && program.is_file() && !is_console(program)
}

/// The program that `program` only starts before it ends, by their names:
/// `HueSyncStarter.exe` next to `HueSync.exe`. The shortcut is the starter's,
/// the windows are the other's.
pub fn started_by(program: &Path) -> Option<PathBuf> {
    let main = program.with_file_name(main_name(program.file_stem()?.to_str()?)?);
    tells(&main).then_some(main)
}

fn main_name(starter: &str) -> Option<String> {
    let lower = starter.to_ascii_lowercase();
    let main = ["starter", "launcher"]
        .iter()
        .find_map(|end| lower.strip_suffix(end))?
        .trim_end_matches([' ', '-', '_', '.']);
    (!main.is_empty()).then(|| format!("{}.exe", &starter[..main.len()]))
}

fn is_console(program: &Path) -> bool {
    let path = HSTRING::from(program.as_os_str());
    let kind =
        unsafe { SHGetFileInfoW(&path, FILE_FLAGS_AND_ATTRIBUTES(0), None, 0, SHGFI_EXETYPE) };
    // "PE" and no Windows version: a console program (or a batch file).
    kind != 0 && kind >> 16 == 0
}

/// Whether the process image `path` is `program`: the same file name, in the
/// program's folder or below it (some start the one in the folder of their
/// version: `Discord\app-1.0\Discord.exe`).
fn is_of(program: &Path, path: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let (program, path) = (lower(program), lower(path));
    program.file_name() == path.file_name()
        && program.parent().is_some_and(|dir| path.starts_with(dir))
}

/// The program of the packaged app a process is of, when it is another of the
/// package's (Files leaves `Files.App.Server.exe` running without its
/// `Files.exe`), as family and path in the package. Not for the system's
/// processes that work for an app (`dllhost.exe` has Notepad's id while
/// Notepad does not run): those are not in its package. Nor for apps whose
/// life the system runs: the Store's `StoreDesktopExtension.exe` stays long
/// after the Store is closed.
fn packaged_main(pid: u32, path: &Path) -> Option<(String, String)> {
    /// By the package's folder (another with every version) and the app.
    type Known = HashMap<(PathBuf, String), Option<String>>;
    static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
    let text = path.to_str()?;
    let (family, rest) = apps::in_package(text)?;
    let id = process::app_user_model_id(pid)?;
    let (of, app) = id.split_once('!')?;
    if !of.eq_ignore_ascii_case(&family) {
        return None;
    }
    let folder = PathBuf::from(&text[..text.len() - rest.len()]);
    let mut known = KNOWN.lock().unwrap();
    let main = known
        .get_or_insert_default()
        .entry((folder, app.to_string()))
        .or_insert_with_key(|(folder, app)| {
            let manifest = std::fs::read_to_string(folder.join("AppxManifest.xml")).ok()?;
            apps::manifest_is_desktop(&manifest, app)
                .then(|| apps::manifest_executable(&manifest, app))?
                .map(|main| main.to_lowercase())
        })
        .clone()?;
    Some((family.to_lowercase(), main))
}

/// This session's processes of `programs`, each with the place in the list
/// of the first program it fits.
fn processes(programs: &[PathBuf]) -> Vec<(usize, u32)> {
    let names: Vec<String> = programs
        .iter()
        .filter_map(|p| Some(p.file_name()?.to_string_lossy().to_lowercase()))
        .collect();
    // Those of packaged apps, as `packaged_main` tells them.
    let packaged: Vec<Option<(String, String)>> = programs
        .iter()
        .map(|p| {
            let (family, rest) = apps::in_package(p.to_str()?)?;
            Some((family.to_lowercase(), rest.to_lowercase()))
        })
        .collect();
    let any_packaged = packaged.iter().any(Option::is_some);
    let session = |pid: u32| {
        let mut id = 0;
        unsafe { ProcessIdToSessionId(pid, &mut id) }
            .ok()
            .map(|_| id)
    };
    let own = std::process::id();
    let ours = session(own);
    let mut found = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let snapshot = Owned::new(snapshot);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(*snapshot, &mut entry);
        while more.is_ok() {
            let pid = entry.th32ProcessID;
            // Without threads: ended, and only still held by somebody.
            if pid != own
                && entry.cntThreads > 0
                && (any_packaged || names.contains(&from_wide(&entry.szExeFile).to_lowercase()))
                && session(pid) == ours
                && let Some(path) = process::image_path(pid)
                && let Some(i) = programs.iter().position(|p| is_of(p, &path)).or_else(|| {
                    let (family, _) = apps::in_package(path.to_str()?)?;
                    let ours = |p: &(String, String)| p.0.eq_ignore_ascii_case(&family);
                    if !packaged.iter().flatten().any(ours) {
                        return None;
                    }
                    let main = packaged_main(pid, &path)?;
                    packaged.iter().position(|p| p.as_ref() == Some(&main))
                })
                && !is_suspended(pid)
            {
                found.push((i, pid));
            }
            more = Process32NextW(*snapshot, &mut entry);
        }
    }
    found
}

/// Whether the system has frozen the process, as it does with Store apps
/// that were closed: they are kept to come back sooner, and do nothing.
fn is_suspended(pid: u32) -> bool {
    /// `PROCESS_EXTENDED_BASIC_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct Extended {
        size: usize,
        basic: PROCESS_BASIC_INFORMATION,
        flags: u32,
    }
    const FROZEN: u32 = 1 << 4;
    let mut info = Extended {
        size: size_of::<Extended>(),
        ..Default::default()
    };
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let process = Owned::new(process);
        NtQueryInformationProcess(
            *process,
            ProcessBasicInformation,
            (&raw mut info).cast(),
            size_of::<Extended>() as u32,
            std::ptr::null_mut(),
        )
        .is_ok()
            && info.flags & FROZEN != 0
    }
}

/// Which of `programs` run, by their place in the list.
pub fn running(programs: &[PathBuf]) -> Vec<usize> {
    if programs.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<usize> = processes(programs).into_iter().map(|(i, _)| i).collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Quits every process of a program without windows: asked to close, ended
/// if it stays. One that has opened a window by then is left alone: it may
/// be asking something. `force`: ended at once. Blocks for seconds.
pub fn quit(program: &Path, force: bool) {
    let pids: Vec<u32> = processes(&[program.to_path_buf()])
        .into_iter()
        .map(|(_, pid)| pid)
        .collect();
    let left = if force {
        pids.iter().filter_map(|&pid| Running::open(pid)).collect()
    } else {
        close(&pids)
    };
    if !force
        && tracker::app_windows()
            .into_iter()
            .any(|w| pids.contains(&process::window_pid(w)))
    {
        log::info!("{} opened a window; not ending it", program.display());
        return;
    }
    for process in left {
        process.end();
    }
}

/// A process held on to, so that its id stays its own.
pub(crate) struct Running {
    pid: u32,
    process: Owned<HANDLE>,
}

impl Running {
    fn open(pid: u32) -> Option<Self> {
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok()?;
        Some(Running {
            pid,
            process: unsafe { Owned::new(process) },
        })
    }

    fn ended_within(&self, time: Duration) -> bool {
        unsafe { WaitForSingleObject(*self.process, time.as_millis() as u32) == WAIT_OBJECT_0 }
    }

    pub(crate) fn end(&self) {
        // A main process may have taken its others with it.
        if !self.ended_within(Duration::ZERO) && !process::terminate(self.pid) {
            log::warn!("cannot end process {}", self.pid);
        }
    }
}

/// Asks processes to close, all their windows (hidden ones too: background
/// apps keep theirs hidden). Gives those still there a few seconds later.
pub(crate) fn close(pids: &[u32]) -> Vec<Running> {
    unsafe extern "system" fn visit(window: HWND, pids: LPARAM) -> BOOL {
        let pids = unsafe { &*(pids.0 as *const &[u32]) };
        if pids.contains(&process::window_pid(window)) {
            let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        true.into()
    }
    let mut left: Vec<Running> = pids.iter().filter_map(|&pid| Running::open(pid)).collect();
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw const pids as isize)) };
    let until = Instant::now() + CLOSES_IN;
    left.retain(|p| !p.ended_within(until.saturating_duration_since(Instant::now())));
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_a_programs_processes() {
        let of = |program: &str, path: &str| is_of(Path::new(program), Path::new(path));
        let discord = r"C:\Users\me\AppData\Local\Discord\Discord.exe";
        assert!(of(
            discord,
            r"c:\users\me\appdata\local\discord\discord.exe"
        ));
        assert!(of(
            discord,
            r"C:\Users\me\AppData\Local\Discord\app-1.0\Discord.exe"
        ));
        assert!(!of(
            discord,
            r"C:\Users\me\AppData\Local\Discord\Update.exe"
        ));
        // Another program that happens to be called the same.
        assert!(!of(discord, r"C:\Games\Discord.exe"));
        assert!(!of(
            discord,
            r"C:\Users\me\AppData\Local\Discord2\Discord.exe"
        ));
    }

    #[test]
    fn a_starter_names_the_program_it_starts() {
        assert_eq!(main_name("HueSyncStarter").as_deref(), Some("HueSync.exe"));
        assert_eq!(main_name("Some-Launcher").as_deref(), Some("Some.exe"));
        assert_eq!(main_name("Launcher"), None);
        assert_eq!(main_name("HueSync"), None);
    }

    #[test]
    fn console_programs_and_explorer_do_not_tell() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows"));
        assert!(!tells(&windows.join("explorer.exe")));
        assert!(!tells(&windows.join(r"System32\cmd.exe")));
        assert!(!tells(&windows.join("no such program.exe")));
        assert!(
            tells(&windows.join(r"System32\mspaint.exe")) || tells(&windows.join("regedit.exe"))
        );
    }

    /// A copy under a name of its own, so that nothing of the user's is
    /// touched.
    #[test]
    fn finds_and_quits_a_program_without_windows() {
        use std::os::windows::process::CommandExt as _;
        let windows = PathBuf::from(std::env::var_os("SystemRoot").expect("Windows"));
        let dir = std::env::temp_dir().join(format!("paw-programs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("folder");
        let program = dir.join("paw-background-test.exe");
        std::fs::copy(windows.join(r"System32\PING.EXE"), &program).expect("copy");
        let programs = [PathBuf::from(r"C:\none\other.exe"), program.clone()];
        assert!(running(&programs).is_empty());

        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = std::process::Command::new(&program)
            .args(["-n", "60", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("program");
        let seen = running(&programs);
        quit(&program, true);
        let ended = child.wait();
        assert_eq!(seen, [1]);
        assert!(ended.is_ok());
        assert!(running(&programs).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
