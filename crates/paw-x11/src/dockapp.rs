//! Dockapps, by Window Maker's convention (`docs/WIDGETS.md`, The dockapp
//! protocol): what a dockapp is and what it says of itself, as read from
//! its leader's properties. Shared by PawShell's own X server
//! (`paw-xserver`) and by the host of dockapps on another X server
//! ([`crate::dockapps`]).
//!
//! A dockapp is a top-level mapped in the withdrawn state (`WM_HINTS`:
//! `StateHint` with `initial_state` 0), or of class `DockApp`. Its icon
//! window, else the window itself, is what is shown, as a widget; the
//! leader is never shown.
//!
//! PawShell's extension, `_PAW_WIDGET` on the leader (CARDINAL, 32 bits):
//! version (1), flags, the plate's colour (0xAARRGGBB, 0: the shell's
//! own), then the sizes it can take, in 64 px cells, each `cols << 8 |
//! rows`, the first the one it starts at. Flag 1: it redraws at any of
//! them (it hears of the new size through ConfigureNotify on the window
//! shown), so the shell resizes the window instead of scaling what it
//! draws.

/// WM_HINTS flags.
const STATE_HINT: u32 = 1 << 1;
const ICON_WINDOW_HINT: u32 = 1 << 3;
const WITHDRAWN_STATE: u32 = 0;
/// `_PAW_WIDGET` flags.
const RESIZABLE: u32 = 1;

/// A dockapp shown as a widget.
#[derive(Clone, Debug)]
pub struct DockApp {
    /// The window shown (its icon window, or the leader itself).
    pub icon: u32,
    pub leader: u32,
    /// WM_CLASS: instance and class.
    pub instance: String,
    pub class: String,
    /// WM_COMMAND: how to start it again.
    pub command: Vec<String>,
    /// _NET_WM_PID and WM_CLIENT_MACHINE: whose process it is.
    pub pid: Option<u32>,
    pub machine: Option<String>,
    /// The size of the window shown.
    pub width: u32,
    pub height: u32,
    /// 32-bit: see-through where it draws nothing.
    pub argb: bool,
    /// Its windows take button presses: clicks are the app's.
    pub takes_clicks: bool,
    /// What `_PAW_WIDGET` says, if it is there.
    pub widget: Option<WidgetHints>,
}

/// PawShell's extension, from `_PAW_WIDGET`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WidgetHints {
    /// It redraws at any of its sizes.
    pub resizable: bool,
    /// The plate's colour (0xAARRGGBB), if not the shell's.
    pub plate: Option<u32>,
    /// Sizes in 64 px cells (columns, rows), the first to start with.
    pub sizes: Vec<(u8, u8)>,
}

/// 32-bit values of a property, as the server's byte order has them
/// (little-endian: ours, and every X server PawShell meets).
pub fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect()
}

/// How to start `pid` again: its executable, then the arguments it was
/// given. `argv[0]` is often only a name; the path that runs replaces it.
#[cfg(unix)]
pub fn process_command(pid: u32) -> Option<Vec<String>> {
    if pid == 0 {
        return None;
    }
    let (exe, cmdline) = image_and_args(pid);
    let exe = exe.map(|path| path.to_string_lossy().into_owned());
    launch_argv(exe.as_deref(), &cmdline)
}

/// `exe` is the process image when that file exists. `cmdline` is the
/// NUL-separated arguments (`/proc/<pid>/cmdline`).
#[cfg(any(unix, test))]
fn launch_argv(exe: Option<&str>, cmdline: &[u8]) -> Option<Vec<String>> {
    let mut args = strings(cmdline);
    let Some(exe) = exe else {
        return (!args.is_empty()).then_some(args);
    };
    if args.is_empty() {
        return Some(vec![exe.to_string()]);
    }
    let first = std::path::Path::new(&args[0]);
    // A bare name, or an absolute path that is no longer there: run the image.
    if !first.is_absolute() || !first.exists() {
        args[0] = exe.to_string();
    }
    Some(args)
}

/// The image and the NUL-separated arguments of a process on this machine.
#[cfg(target_os = "linux")]
fn image_and_args(pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .filter(|path| path.exists());
    let args = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    (exe, args)
}

/// FreeBSD has no procfs by default: the kernel's pathname and argument vector.
#[cfg(target_os = "freebsd")]
fn image_and_args(pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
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

#[cfg(all(unix, not(any(target_os = "linux", target_os = "freebsd"))))]
fn image_and_args(_pid: u32) -> (Option<std::path::PathBuf>, Vec<u8>) {
    (None, Vec::new())
}

/// NUL-separated strings (WM_CLASS, WM_COMMAND).
pub fn strings(data: &[u8]) -> Vec<String> {
    let data = data.strip_suffix(&[0]).unwrap_or(data);
    if data.is_empty() {
        return Vec::new();
    }
    data.split(|&b| b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

/// If a window with these `WM_HINTS` (as words) and class is a dockapp's
/// leader: `Some` of its icon window (0: none, the leader is shown).
pub fn shown_by(hints: &[u32], class: Option<&str>) -> Option<u32> {
    let withdrawn = hints.len() >= 3 && hints[0] & STATE_HINT != 0 && hints[2] == WITHDRAWN_STATE;
    if !withdrawn && class != Some("DockApp") {
        return None;
    }
    Some(if hints.len() >= 5 && hints[0] & ICON_WINDOW_HINT != 0 {
        hints[4]
    } else {
        0
    })
}

#[cfg(test)]
mod command_tests {
    use super::launch_argv;

    fn argv(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().copied().map(str::to_string).collect())
    }

    #[test]
    fn image_replaces_a_bare_name() {
        assert_eq!(
            launch_argv(Some("/usr/bin/nm-applet"), b"nm-applet\0--indicator\0"),
            argv(&["/usr/bin/nm-applet", "--indicator"])
        );
    }

    #[test]
    fn keeps_an_absolute_command_and_falls_back() {
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_str().unwrap();
        let raw = format!("{exe}\0-c\0");
        assert_eq!(
            launch_argv(Some("/missing"), raw.as_bytes()),
            argv(&[exe, "-c"])
        );
        assert_eq!(
            launch_argv(None, b"/bin/sh\0-c\0"),
            argv(&["/bin/sh", "-c"])
        );
        assert_eq!(launch_argv(None, b""), None);
        assert_eq!(
            launch_argv(Some("/usr/bin/paw-theme"), b""),
            argv(&["/usr/bin/paw-theme"])
        );
    }
}

/// `_PAW_WIDGET`, as words.
pub fn widget_hints(words: &[u32]) -> Option<WidgetHints> {
    (words.len() >= 3 && words[0] >= 1).then(|| WidgetHints {
        resizable: words[1] & RESIZABLE != 0,
        plate: Some(words[2]).filter(|&c| c != 0),
        sizes: words[3..]
            .iter()
            .map(|&s| ((s >> 8) as u8, s as u8))
            .filter(|&(c, r)| (1..=8).contains(&c) && (1..=8).contains(&r))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nul_separated() {
        assert_eq!(strings(b"wmclock\0WMClock\0"), ["wmclock", "WMClock"]);
        assert_eq!(strings(b"a\0\0b"), ["a", "", "b"]);
        assert!(strings(b"").is_empty());
    }

    #[test]
    fn recognised() {
        // StateHint | IconWindowHint, withdrawn, icon window 7.
        let hints = [STATE_HINT | ICON_WINDOW_HINT, 0, 0, 0, 7];
        assert_eq!(shown_by(&hints, None), Some(7));
        // Withdrawn but no StateHint: an empty field, not a dockapp.
        assert_eq!(shown_by(&[0, 0, 0], None), None);
        assert_eq!(shown_by(&[], Some("DockApp")), Some(0));
        assert_eq!(shown_by(&[STATE_HINT, 0, 1], Some("XTerm")), None);
    }

    #[test]
    fn paw_widget() {
        let h = widget_hints(&[1, 1, 0, 0x0202, 0x0101, 0x0900]).unwrap();
        assert!(h.resizable);
        assert_eq!(h.plate, None);
        assert_eq!(h.sizes, [(2, 2), (1, 1)]);
        assert_eq!(widget_hints(&[0, 1, 0]), None);
    }
}
