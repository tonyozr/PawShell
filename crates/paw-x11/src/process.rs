//! What a process is, as the system tells: its program and arguments, and
//! the process at the other end of a socket.

use std::path::PathBuf;

use paw_core::activity::{Party, Starter};

/// The program a process runs.
pub fn program(pid: u32) -> Option<PathBuf> {
    image_and_args(pid).0
}

/// The process that connected a Unix socket.
#[cfg(target_os = "linux")]
pub fn at_other_end(socket: &impl std::os::fd::AsRawFd) -> Option<u32> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the kernel writes at most `len` bytes of a plain structure.
    let known = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut peer).cast(),
            &mut len,
        )
    } == 0;
    (known && peer.pid > 0).then_some(peer.pid as u32)
}

/// The process that connected a Unix socket (known since FreeBSD 13).
#[cfg(target_os = "freebsd")]
pub fn at_other_end(socket: &impl std::os::fd::AsRawFd) -> Option<u32> {
    // SAFETY: a plain structure, for which zeros are a value.
    let mut peer: libc::xucred = unsafe { std::mem::zeroed() };
    let mut len = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the kernel writes at most `len` bytes of it.
    let pid = unsafe {
        let known = libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERCRED,
            (&raw mut peer).cast(),
            &mut len,
        ) == 0;
        if known {
            peer.cr_pid__c_anonymous_union.cr_pid
        } else {
            0
        }
    };
    (pid > 0).then_some(pid as u32)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "freebsd"))))]
pub fn at_other_end(_: &impl std::os::fd::AsRawFd) -> Option<u32> {
    None
}

#[cfg(target_os = "linux")]
pub fn image_and_args(pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .filter(|path| path.exists());
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    (exe, args)
}

/// FreeBSD has no procfs by default: the kernel's pathname and argument vector.
#[cfg(target_os = "freebsd")]
pub fn image_and_args(pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
    use std::os::unix::ffi::OsStringExt as _;
    let bytes = |what: libc::c_int| -> Option<Vec<u8>> {
        let mib = [libc::CTL_KERN, libc::KERN_PROC, what, pid as libc::c_int];
        let mut len = 0usize;
        let sized = unsafe {
            libc::sysctl(
                mib.as_ptr(),
                mib.len() as libc::c_uint,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null(),
                0,
            )
        } == 0
            && len > 0;
        if !sized {
            return None;
        }
        let mut buf = vec![0u8; len];
        let ok = unsafe {
            libc::sysctl(
                mib.as_ptr(),
                mib.len() as libc::c_uint,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null(),
                0,
            )
        } == 0;
        buf.truncate(len);
        ok.then_some(buf).filter(|b| !b.is_empty())
    };
    let exe = bytes(libc::KERN_PROC_PATHNAME).map(|mut path| {
        if path.last() == Some(&0) {
            path.pop();
        }
        std::ffi::OsString::from_vec(path).into()
    });
    let exe = exe.filter(|path: &std::path::PathBuf| path.exists());
    (exe, bytes(libc::KERN_PROC_ARGS).unwrap_or_default())
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn image_and_args(_pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
    (None, Vec::new())
}

/// What a process is for the activity monitor (`paw_core::activity`): its
/// program, and those that started it. To be asked at once: tools end soon.
pub fn party(pid: u32) -> Party {
    if pid == 0 {
        return Party::default();
    }
    let (program, args) = image_and_args(pid);
    let name = name_of(pid, program.as_deref(), &args);
    let mut from = Vec::new();
    let mut at = pid;
    let own = std::process::id();
    for _ in 0..12 {
        let Some(parent) = parent(at).filter(|p| *p > 1 && *p != own) else {
            break;
        };
        at = parent;
        let (program, args) = image_and_args(at);
        let name = name_of(at, program.as_deref(), &args);
        // The session: everything comes from it.
        if SESSION.contains(&name.as_str()) || name.starts_with("dbus-") {
            break;
        }
        if !SHELLS.contains(&name.as_str()) && !name.is_empty() {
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

const SHELLS: &[&str] = &[
    "sh", "bash", "dash", "zsh", "fish", "ksh", "env", "timeout", "nohup", "setsid", "sudo",
    "xargs",
];
const SESSION: &[&str] = &[
    "systemd",
    "pawshell",
    "pawland",
    "pawshell-session",
    "pawshell-wayland-session",
    "gnome-session-binary",
    "gnome-shell",
    "plasmashell",
    "gdm-x-session",
    "gdm-wayland-session",
    "sddm-helper",
    "login",
    "init",
];
const INTERPRETERS: &[&str] = &[
    "python", "node", "nodejs", "ruby", "perl", "bun", "deno", "java", "sh", "bash", "dash", "zsh",
];

/// A program's name; the script's, when it is an interpreter's.
fn name_of(pid: u32, program: Option<&std::path::Path>, args: &[u8]) -> String {
    let args: Vec<String> = (args.split(|b| *b == 0).filter(|a| !a.is_empty()))
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    let short = |path: &str| {
        let name = path.rsplit('/').next().unwrap_or(path);
        name.trim_start_matches('-').to_string()
    };
    let title = || comm(pid).filter(|c| !c.is_empty());
    let Some(name) = program
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| args.first().map(|a| short(a)))
    else {
        return title().unwrap_or_default();
    };
    let plain = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    // Programs kept by version ("versions/2.1.0") say their name themselves.
    if plain.is_empty() {
        return title().unwrap_or(name);
    }
    if INTERPRETERS.contains(&plain) {
        let mut rest = args.iter().skip(1);
        while let Some(arg) = rest.next() {
            match arg.as_str() {
                "-m" => return rest.next().map(|m| short(m)).unwrap_or(name),
                "-c" | "-e" => break,
                _ if arg.starts_with('-') => {}
                script => {
                    let script = short(script);
                    let script = script.split('.').next().unwrap_or(&script).to_string();
                    // "cli.js", "index.js" say nothing; the process's title may.
                    let vague = matches!(script.as_str(), "cli" | "index" | "main" | "__main__");
                    let told = title().filter(|t| vague && !t.starts_with(plain));
                    return told.unwrap_or(script);
                }
            }
        }
        return plain.to_string();
    }
    name
}

#[cfg(target_os = "linux")]
fn comm(pid: u32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    Some(name.trim_end().to_string())
}

#[cfg(target_os = "linux")]
fn parent(pid: u32) -> Option<u32> {
    // "pid (name) state ppid …"; the name can have anything in it.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "freebsd")]
fn info(pid: u32) -> Option<libc::kinfo_proc> {
    let mib = [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid as libc::c_int,
    ];
    // SAFETY: a plain structure, for which zeros are a value; the kernel
    // writes at most `len` bytes of it.
    unsafe {
        let mut info: libc::kinfo_proc = std::mem::zeroed();
        let mut len = size_of_val(&info);
        let known = libc::sysctl(
            mib.as_ptr(),
            mib.len() as libc::c_uint,
            (&raw mut info).cast(),
            &mut len,
            std::ptr::null(),
            0,
        ) == 0;
        (known && len == size_of_val(&info)).then_some(info)
    }
}

#[cfg(target_os = "freebsd")]
fn comm(pid: u32) -> Option<String> {
    let name = info(pid)?.ki_comm;
    let bytes: Vec<u8> = name.iter().map(|c| *c as u8).collect();
    let name = bytes.split(|b| *b == 0).next()?;
    Some(String::from_utf8_lossy(name).into_owned())
}

#[cfg(target_os = "freebsd")]
fn parent(pid: u32) -> Option<u32> {
    u32::try_from(info(pid)?.ki_ppid).ok()
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn comm(_: u32) -> Option<String> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn parent(_: u32) -> Option<u32> {
    None
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let name = |program: &str, args: &str| {
            let args = args.replace(' ', "\0");
            name_of(0, Some(program.as_ref()), args.as_bytes())
        };
        assert_eq!(name("/usr/bin/xdotool", "xdotool key a"), "xdotool");
        assert_eq!(
            name("/usr/bin/python3.14", "python3 -u /a/agent.py x"),
            "agent"
        );
        assert_eq!(
            name("/usr/bin/python3.14", "python3 -m http.server"),
            "http.server"
        );
        assert_eq!(name("/usr/bin/python3.14", "python3 -c pass"), "python");
        assert_eq!(name("/usr/bin/bash", "bash"), "bash");
    }

    #[test]
    fn a_tool_and_what_started_it() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        // Until it is `sleep` and not yet a copy of us.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let party = party(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            party.name == "sleep" || party.name == "coreutils",
            "{party:?}"
        );
        assert_eq!(parent(child.id()), None);
    }
}
