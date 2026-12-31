//! Process identity: image path and human readable name.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use paw_core::activity::{Party, Starter};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, HWND, LPARAM};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetClassNameW, GetWindowThreadProcessId,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

use crate::from_wide;

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

pub fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

/// AppUserModelID of a packaged process (`None` for classic desktop apps).
pub fn app_user_model_id(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let status = GetApplicationUserModelId(
            process,
            &mut len,
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
        );
        let _ = CloseHandle(process);
        (status == ERROR_SUCCESS).then(|| from_wide(&buf))
    }
}

/// Whether this is the program that has the frames of UWP apps.
pub fn is_frame_host(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
}

/// UWP apps are hosted by `ApplicationFrameHost.exe`; the real process owns
/// the `Windows.UI.Core.CoreWindow` child. Returns the pid that should be
/// used to identify the app owning `hwnd`.
pub fn effective_pid(hwnd: HWND, pid: u32, path: &Path) -> u32 {
    if !is_frame_host(path) {
        return pid;
    }
    struct Search {
        host_pid: u32,
        found: u32,
    }
    unsafe extern "system" fn visit(child: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut class = [0u16; 64];
        let n = unsafe { GetClassNameW(child, &mut class) } as usize;
        if String::from_utf16_lossy(&class[..n]) == "Windows.UI.Core.CoreWindow" {
            let pid = window_pid(child);
            if pid != search.host_pid {
                search.found = pid;
                return false.into();
            }
        }
        true.into()
    }
    let mut search = Search {
        host_pid: pid,
        found: 0,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(hwnd),
            Some(visit),
            LPARAM(&mut search as *mut Search as isize),
        );
    }
    if search.found != 0 { search.found } else { pid }
}

/// `FileDescription` from the version resource, falling back to the file stem.
pub fn app_display_name(path: &Path) -> String {
    file_description(path)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut chars = stem.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => stem,
            }
        })
}

fn file_description(path: &Path) -> Option<String> {
    let path = HSTRING::from(path.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr() as *mut c_void).ok()?;

        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(
            data.as_ptr() as *const c_void,
            w!("\\VarFileInfo\\Translation"),
            &mut ptr,
            &mut len,
        )
        .as_bool()
            || len < 4
        {
            return None;
        }
        let lang = *(ptr as *const u16);
        let codepage = *(ptr as *const u16).add(1);
        let key = HSTRING::from(format!(
            "\\StringFileInfo\\{lang:04x}{codepage:04x}\\FileDescription"
        ));
        if !VerQueryValueW(data.as_ptr() as *const c_void, &key, &mut ptr, &mut len).as_bool()
            || len == 0
        {
            return None;
        }
        let text = std::slice::from_raw_parts(ptr as *const u16, len as usize);
        Some(from_wide(text).trim().to_string())
    }
}

/// What a process is for the activity monitor (`paw_core::activity`): its
/// program, and those that started it. To be asked at once:
/// tools end soon.
pub fn party(pid: u32) -> Party {
    if pid == 0 {
        return Party::default();
    }
    let program = image_path(pid);
    let all = processes();
    let name = name_of(pid, program.as_deref(), &all);
    let mut from = Vec::new();
    let mut at = pid;
    for _ in 0..12 {
        let Some(parent) = parent(at, &all) else {
            break;
        };
        at = parent;
        let program = image_path(at);
        let name = name_of(at, program.as_deref(), &all);
        let plain = name.to_lowercase();
        if name.is_empty() || SESSION.contains(&plain.as_str()) {
            break;
        }
        if !SHELLS.contains(&plain.as_str()) {
            from.push(Starter {
                pid: at,
                program,
                name,
            });
        }
    }
    Party {
        pid,
        program,
        name,
        from,
    }
}

/// Command lines and what they run in: they say nothing of who is behind it.
const SHELLS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "bash",
    "sh",
    "conhost",
    "openconsole",
];
/// The session: everything comes from it.
const SESSION: &[&str] = &[
    "pawshell",
    "pawsession",
    "explorer",
    "userinit",
    "winlogon",
    "svchost",
    "services",
    "sihost",
    "system",
];
const INTERPRETERS: &[&str] = &[
    "python", "pythonw", "py", "node", "bun", "deno", "ruby", "perl", "java", "javaw",
];

/// A running process: number, parent, file name.
struct Running {
    pid: u32,
    parent: u32,
    file: String,
}

fn processes() -> Vec<Running> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut all = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return all;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            all.push(Running {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                file: from_wide(&entry.szExeFile),
            });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    all
}

/// The process that started another, if it still runs: its number may be
/// another's by now, one that began later.
fn parent(pid: u32, all: &[Running]) -> Option<u32> {
    let parent = all.iter().find(|p| p.pid == pid)?.parent;
    let known = parent != 0 && all.iter().any(|p| p.pid == parent);
    (known && started(parent)? <= started(pid)?).then_some(parent)
}

fn started(pid: u32) -> Option<u64> {
    use windows::Win32::System::Threading::GetProcessTimes;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        let known = GetProcessTimes(process, created, exited, kernel, user);
        let _ = CloseHandle(process);
        known.ok()?;
        Some(u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime))
    }
}

/// The processes of the user's session.
pub(crate) fn in_our_session() -> Vec<u32> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let session = |pid: u32| {
        let mut session = 0u32;
        let known = unsafe { ProcessIdToSessionId(pid, &mut session) };
        known.is_ok().then_some(session)
    };
    let own = session(std::process::id());
    let all = processes().into_iter().map(|p| p.pid);
    all.filter(|pid| session(*pid) == own).collect()
}

pub(crate) fn stem(path: &Path) -> String {
    let stem = path.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

/// A program's name; the script's, when it is an interpreter's.
fn name_of(pid: u32, program: Option<&Path>, all: &[Running]) -> String {
    // Other users' and protected ones do not tell their path.
    let file = || all.iter().find(|p| p.pid == pid).map(|p| p.file.as_str());
    let Some(name) = program.or_else(|| file().map(Path::new)).map(stem) else {
        return String::new();
    };
    let plain = name.to_lowercase();
    let plain = plain.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    if !INTERPRETERS.contains(&plain) {
        return name;
    }
    let line = crate::system::process_command_line(pid).unwrap_or_default();
    script(&crate::system::split_command_line(&line)).unwrap_or(name)
}

/// The script among an interpreter's arguments, if its name says anything.
fn script(args: &[String]) -> Option<String> {
    let mut rest = args.iter().skip(1);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-m" => return rest.next().cloned(),
            "-c" | "-e" | "-" => return None,
            _ if arg.starts_with('-') => {}
            path => {
                let name = stem(Path::new(path));
                let vague = matches!(name.as_str(), "cli" | "index" | "main" | "__main__");
                return (!vague && !name.is_empty()).then_some(name);
            }
        }
    }
    None
}

/// Ends a process at once (Force Quit). Never this one.
pub fn terminate(pid: u32) -> bool {
    use windows::Win32::System::Threading::{PROCESS_TERMINATE, TerminateProcess};
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ended = TerminateProcess(process, 1).is_ok();
        let _ = CloseHandle(process);
        ended
    }
}

/// The job whose processes end with this one. Only this process holds
/// it, and never closes it: the system does when the process ends,
/// however it ends, and a job set so ends what is in it then.
fn job() -> windows::core::Result<HANDLE> {
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    static JOB: OnceLock<windows::core::Result<usize>> = OnceLock::new();
    JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null())?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if let Err(err) = set {
            let _ = CloseHandle(job);
            return Err(err);
        }
        Ok(job.0 as usize)
    })
    .clone()
    .map(|job| HANDLE(job as *mut c_void))
}

/// Makes a process this one started end when this one does: on quitting,
/// restarting, crashing or being ended. What that process starts from
/// then on ends with it.
pub fn end_with_us(process: &impl AsRawHandle) -> windows::core::Result<()> {
    use windows::Win32::System::JobObjects::AssignProcessToJobObject;
    unsafe { AssignProcessToJobObject(job()?, HANDLE(process.as_raw_handle())) }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    #[test]
    fn scripts_have_names() {
        let script = |line: &str| {
            let args: Vec<String> = line.split(' ').map(str::to_string).collect();
            super::script(&args)
        };
        assert_eq!(
            script(r"python -u C:\a\agent.py x").as_deref(),
            Some("agent")
        );
        assert_eq!(
            script("python -m http.server").as_deref(),
            Some("http.server")
        );
        assert_eq!(script("python -c pass"), None);
        assert_eq!(script(r"node C:\a\cli.js"), None);
    }

    #[test]
    fn knows_itself_and_who_started_it() {
        let own = std::process::id();
        let party = super::party(own);
        let program = std::env::current_exe().unwrap();
        assert_eq!(party.program.as_ref(), Some(&program));
        assert_eq!(party.name, super::stem(&program));
        assert!(!party.from.is_empty(), "{party:?}");
        assert!(super::in_our_session().contains(&own));
    }

    const ROLE: &str = "PAW_END_WITH_US_ROLE";
    const TEST: &str = "process::tests::what_we_started_ends_when_we_are_ended";

    /// This test again, as another of its parts.
    fn again(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().expect("test program"));
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(ROLE, role);
        command
    }

    /// The test runs itself three times: as the test proper, as the
    /// process standing for the shell, and as a program that one starts.
    #[test]
    fn what_we_started_ends_when_we_are_ended() {
        match std::env::var(ROLE).as_deref() {
            Ok("shell") => {
                let started = again("started")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("program");
                super::end_with_us(&started).expect("joins the job");
                println!("started={}", started.id());
                std::thread::sleep(Duration::from_secs(60));
                std::process::exit(0);
            }
            Ok("started") => {
                std::thread::sleep(Duration::from_secs(60));
                std::process::exit(0);
            }
            _ => {}
        }
        let mut shell = again("shell")
            .stdout(Stdio::piped())
            .spawn()
            .expect("shell");
        let pid: u32 = BufReader::new(shell.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("started=")?.parse().ok())
            .expect("the program's pid");
        let started = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.expect("program");

        // The hardest way to go: no code of the shell's runs.
        shell.kill().expect("ends the shell");
        shell.wait().expect("the shell ended");
        let ended = unsafe { WaitForSingleObject(started, 5000) } == WAIT_OBJECT_0;
        unsafe {
            let _ = CloseHandle(started);
        }
        if !ended {
            super::terminate(pid);
        }
        assert!(ended, "the program outlived the process that started it");
    }
}
