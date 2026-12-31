//! Who looks at the screen or types for the user, as far as Windows tells,
//! for the activity monitor (`paw_core::activity`).
//!
//! - Pictures of the screen by Windows.Graphics.Capture: the privacy
//!   settings' own record of which program did so, and when
//!   (`ConsentStore`). Those who copy the screen with GDI or Desktop
//!   Duplication are not told of anywhere.
//! - Keys pressed by programs (`SendInput`): our keyboard hook sees that
//!   they are, not whose.
//!
//! X clients of our own X server are followed there.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use paw_core::activity::{Deed, Party, Report, Way, Whom, report};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::core::{HSTRING, PWSTR, w};

const STORE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
const CAPTURES: [&str; 2] = [
    "graphicsCaptureProgrammatic",
    "graphicsCaptureWithoutBorder",
];

/// A key came that no keyboard sent.
static INJECTED: AtomicBool = AtomicBool::new(false);

/// From the keyboard hook, which must be quick.
pub(crate) fn key_injected() {
    INJECTED.store(true, Ordering::Relaxed);
}

/// Looks from now on, on a thread of its own.
pub fn start() {
    let run = || {
        // Those before us are no news.
        let mut known = captures();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if INJECTED.swap(false, Ordering::Relaxed) {
                tell(Party::default(), Deed::Type);
            }
            let now = captures();
            for (program, (started, stopped)) in &now {
                let going_on = *stopped == 0 && *started != 0;
                if going_on || known.get(program) != Some(&(*started, *stopped)) {
                    tell(party(program), Deed::Look);
                }
            }
            known = now;
        }
    };
    let thread = std::thread::Builder::new().name("paw-activity".into());
    if let Err(err) = thread.spawn(run) {
        log::warn!("activity: {err}");
    }
}

fn tell(who: Party, deed: Deed) {
    report(Report {
        who,
        deed,
        whom: Whom::Everything,
        way: Way::System,
    });
}

/// A program as the store names it: a path with # for \, or a package.
fn party(program: &str) -> Party {
    let path = program.contains('#').then(|| program.replace('#', r"\"));
    let path = path.map(PathBuf::from);
    let name = match &path {
        Some(path) => path.file_stem().map(|n| n.to_string_lossy().into_owned()),
        None => program.split('_').next().map(str::to_string),
    };
    Party {
        program: path,
        name: name.unwrap_or_default(),
        ..Party::default()
    }
}

/// When each program last began and ended to take pictures; an end of 0:
/// it does now.
fn captures() -> HashMap<String, (u64, u64)> {
    let mut all = HashMap::new();
    for capability in CAPTURES {
        for place in ["", r"\NonPackaged"] {
            let path = format!(r"{STORE}\{capability}{place}");
            let Some(key) = open(HKEY_CURRENT_USER, &path) else {
                continue;
            };
            for name in children(&key) {
                let Some(program) = open(key.0, &name) else {
                    continue;
                };
                let started = number(&program, true);
                let stopped = number(&program, false);
                if let (Some(started), Some(stopped)) = (started, stopped) {
                    all.insert(name, (started, stopped));
                }
            }
        }
    }
    all
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open(parent: HKEY, path: &str) -> Option<Key> {
    let mut key = HKEY::default();
    let code = unsafe { RegOpenKeyExW(parent, &HSTRING::from(path), None, KEY_READ, &mut key) };
    (code == ERROR_SUCCESS).then_some(Key(key))
}

fn children(key: &Key) -> Vec<String> {
    let mut names = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let buffer = PWSTR(name.as_mut_ptr());
        let code =
            unsafe { RegEnumKeyExW(key.0, index, Some(buffer), &mut len, None, None, None, None) };
        if code != ERROR_SUCCESS {
            break;
        }
        names.push(String::from_utf16_lossy(&name[..len as usize]));
    }
    names
}

fn number(key: &Key, start: bool) -> Option<u64> {
    let name = if start {
        w!("LastUsedTimeStart")
    } else {
        w!("LastUsedTimeStop")
    };
    let mut value = [0u8; 8];
    let mut len = 8u32;
    let mut kind = REG_VALUE_TYPE::default();
    let code = unsafe {
        RegQueryValueExW(
            key.0,
            name,
            None,
            Some(&mut kind),
            Some(value.as_mut_ptr()),
            Some(&mut len),
        )
    };
    (code == ERROR_SUCCESS && len == 8).then(|| u64::from_le_bytes(value))
}
