//! Who looks into, or acts for, whom: apps that take pictures of the
//! screen or of other apps' windows, type and click in them, move them,
//! follow what is typed. AI agents that use the computer do all of it.
//! PawShell shows it in the menu bar; it hinders nobody.
//!
//! Whatever part of the shell sees such a thing says so ([`report`]): our X
//! server, the Xorg we run on, the Wayland compositor, D-Bus, the platform.
//! The shell keeps a [`Log`] of it.

pub mod x;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

/// What was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deed {
    /// Takes pictures: a screenshot, a recording.
    Look,
    /// Reads what is in windows, as assistive technologies do.
    Read,
    /// Follows what is typed in other apps.
    Listen,
    /// Reads the clipboard while another app is in use.
    Clipboard,
    /// Presses keys, enters text.
    Type,
    /// Clicks, moves the pointer.
    Click,
    /// Moves, closes, activates windows.
    Manage,
    /// Takes pictures with the camera.
    Camera,
    /// Records with the microphone.
    Microphone,
}

/// What kind of access a deed is: one indicator each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// It sees.
    Sees,
    /// It learns what the user types or copies.
    Hears,
    /// It acts.
    Acts,
    /// It uses the camera.
    Camera,
    /// It uses the microphone.
    Microphone,
}

impl Deed {
    pub fn kind(self) -> Kind {
        match self {
            Deed::Look | Deed::Read => Kind::Sees,
            Deed::Listen | Deed::Clipboard => Kind::Hears,
            Deed::Type | Deed::Click | Deed::Manage => Kind::Acts,
            Deed::Camera => Kind::Camera,
            Deed::Microphone => Kind::Microphone,
        }
    }

    /// Whether it can go on for a time, and then ends; the others are done
    /// at once.
    fn lasts(self) -> bool {
        match self {
            Deed::Look | Deed::Read | Deed::Listen | Deed::Camera | Deed::Microphone => true,
            Deed::Clipboard | Deed::Type | Deed::Click | Deed::Manage => false,
        }
    }
}

/// Which way it went, as we saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    X11,
    Wayland,
    /// The desktop portal: the user was asked.
    Portal,
    Accessibility,
    /// An input device made by a program (uinput).
    Device,
    /// The operating system's own means.
    System,
}

impl Way {
    pub fn label(self) -> &'static str {
        match self {
            Way::X11 => "X11",
            Way::Wayland => "Wayland",
            Way::Portal => "the desktop portal",
            Way::Accessibility => "accessibility",
            Way::Device => "a virtual input device",
            Way::System => "the system",
        }
    }
}

/// The program that did it. Read as soon as it is seen: tools such as
/// `xdotool` are gone a moment later.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Party {
    /// 0: not known.
    pub pid: u32,
    pub program: Option<PathBuf>,
    /// The program's name, a script's when an interpreter runs one; empty:
    /// not known.
    pub name: String,
    /// The programs it was started from, the nearest first, without shells.
    pub from: Vec<Starter>,
}

/// A program that started another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Starter {
    pub pid: u32,
    pub program: Option<PathBuf>,
    pub name: String,
}

/// What it was done to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whom {
    /// The whole screen, or whatever app is in use.
    Everything,
    /// An app: its process (0: not known) and its name or window title.
    App { pid: u32, name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Report {
    pub who: Party,
    pub deed: Deed,
    pub whom: Whom,
    pub way: Way,
}

/// Lets the same through once a second: a recording is many pictures.
pub struct Throttle<K>(HashMap<K, Instant>);

impl<K> Default for Throttle<K> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

const AGAIN: Duration = Duration::from_secs(1);

impl<K: std::hash::Hash + Eq> Throttle<K> {
    pub fn passes(&mut self, what: K) -> bool {
        if (self.0.get(&what)).is_some_and(|at| at.elapsed() < AGAIN) {
            return false;
        }
        if self.0.len() > 256 {
            self.0.retain(|_, at| at.elapsed() < AGAIN);
        }
        self.0.insert(what, Instant::now());
        true
    }
}

type Same = (u32, String, Deed, Whom, Way);

struct Sink {
    to: async_channel::Sender<Report>,
    throttle: Mutex<Throttle<Same>>,
}

static SINK: OnceLock<Sink> = OnceLock::new();

/// Reports go here from now on; for the shell, once.
pub fn listen() -> async_channel::Receiver<Report> {
    let (to, from) = async_channel::unbounded();
    let throttle = Mutex::default();
    let _ = SINK.set(Sink { to, throttle });
    from
}

/// Whether anybody listens: else there is no need to look.
pub fn wanted() -> bool {
    SINK.get().is_some()
}

/// Says what was seen. From any thread, as often as it happens.
pub fn report(report: Report) {
    let Some(sink) = SINK.get() else { return };
    let same = (
        report.who.pid,
        report.who.name.clone(),
        report.deed,
        report.whom.clone(),
        report.way,
    );
    if sink.throttle.lock().unwrap().passes(same) {
        let _ = sink.to.try_send(report);
    }
}

/// Programs of ours: what they do is the shell's work, and is not shown.
/// By process and the program it ran then (process numbers come again).
static TRUSTED: Mutex<Option<HashMap<u32, Option<PathBuf>>>> = Mutex::new(None);

/// A widget, or another program the shell runs as a part of itself.
pub fn trust(pid: u32, program: Option<PathBuf>) {
    let mut trusted = TRUSTED.lock().unwrap();
    trusted.get_or_insert_default().insert(pid, program);
}

/// Whether what it does is not to be shown: it is a part of PawShell, a
/// widget, or something one of them started.
pub fn is_trusted(who: &Party) -> bool {
    if who.pid == std::process::id() || is_ours(who.program.as_deref()) {
        return true;
    }
    let trusted = TRUSTED.lock().unwrap();
    let Some(trusted) = trusted.as_ref() else {
        return false;
    };
    let known = |pid: u32, program: &Option<PathBuf>| {
        (trusted.get(&pid)).is_some_and(|p| p.is_none() || program.is_none() || p == program)
    };
    known(who.pid, &who.program) || who.from.iter().any(|s| known(s.pid, &s.program))
}

/// PawShell's own programs, where it is installed itself.
fn is_ours(program: Option<&std::path::Path>) -> bool {
    static HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    let home = HOME.get_or_init(|| {
        let own = std::env::current_exe().ok()?;
        own.parent().map(|p| p.to_path_buf())
    });
    let (Some(program), Some(home)) = (program, home) else {
        return false;
    };
    let name = program.file_stem().unwrap_or_default().to_string_lossy();
    // A program replaced while it runs (an update).
    let name = name.trim_end_matches(" (deleted)");
    let ours = matches!(
        name,
        "pawshell" | "pawland" | "pawsplit" | "pawsession" | "xstage"
    ) || name.starts_with("paw-");
    ours && program.parent() == Some(home)
}

/// Something that happened, once or many times.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub report: Report,
    pub count: u32,
    pub first: SystemTime,
    /// When the last time began: before `last` if it went on.
    pub since: SystemTime,
    pub last: SystemTime,
}

/// What was done at once is news for so long.
const NEWS: Duration = Duration::from_secs(8);
/// What goes on is told of every second. Not any more for so long: it ended.
const ENDED: Duration = Duration::from_secs(3);

impl Entry {
    /// Whether it happens now, or did a moment ago when it is a thing of a
    /// moment: a key, a single screenshot.
    pub fn is_now(&self, now: SystemTime) -> bool {
        let went_on = self.last.duration_since(self.since).unwrap_or_default() >= AGAIN;
        let lasts = self.report.deed.lasts() && went_on;
        let stays = if lasts { ENDED } else { NEWS };
        now.duration_since(self.last).unwrap_or_default() < stays
    }
}

/// Everything since the start, or since the user cleared it.
#[derive(Clone, Debug, Default)]
pub struct Log {
    /// Those that began last first.
    entries: Vec<Entry>,
}

/// The same again after less than this is still the same time.
const PAUSE: Duration = Duration::from_secs(5);

/// More are not kept: the oldest go.
const MOST: usize = 300;

impl Log {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn add(&mut self, report: Report, now: SystemTime) {
        let same = |e: &Entry| {
            let (a, b) = (&e.report, &report);
            let starter = |r: &Report| r.who.from.first().map(|s| s.name.clone());
            a.deed == b.deed
                && a.way == b.way
                && a.who.name == b.who.name
                && a.who.program == b.who.program
                && starter(a) == starter(b)
                && match (&a.whom, &b.whom) {
                    (Whom::Everything, Whom::Everything) => true,
                    (Whom::App { name: a, .. }, Whom::App { name: b, .. }) => a == b,
                    _ => false,
                }
        };
        let entry = match self.entries.iter().position(same) {
            Some(index) => {
                let entry = &mut self.entries[index];
                let again = now.duration_since(entry.last).unwrap_or_default() > PAUSE;
                entry.last = now;
                entry.report = report;
                // A recording is one thing, however long it goes on, and
                // stays in its place: two at once would change theirs.
                if !again {
                    return;
                }
                entry.count += 1;
                entry.since = now;
                self.entries.remove(index)
            }
            None => Entry {
                report,
                count: 1,
                first: now,
                since: now,
                last: now,
            },
        };
        self.entries.insert(0, entry);
        self.entries.truncate(MOST);
    }

    /// The latest of each kind there is, in the kinds' order, and whether it
    /// happens now. One that does goes before a later one that ended.
    pub fn latest(&self, now: SystemTime) -> Vec<(Kind, &Entry, bool)> {
        let mut latest: Vec<(Kind, &Entry, bool)> = Vec::new();
        for entry in &self.entries {
            let kind = entry.report.deed.kind();
            let is_now = entry.is_now(now);
            match latest.iter_mut().find(|(k, ..)| *k == kind) {
                Some(known) if is_now && !known.2 => *known = (kind, entry, true),
                Some(_) => {}
                None => latest.push((kind, entry, is_now)),
            }
        }
        latest.sort_by_key(|(kind, ..)| *kind);
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report_of(name: &str, deed: Deed, whom: &str) -> Report {
        Report {
            who: Party {
                pid: 7,
                name: name.into(),
                ..Party::default()
            },
            deed,
            whom: Whom::App {
                pid: 9,
                name: whom.into(),
            },
            way: Way::X11,
        }
    }

    #[test]
    fn the_same_is_one_entry() {
        let mut log = Log::default();
        let start = SystemTime::UNIX_EPOCH;
        let later = start + Duration::from_secs(9);
        log.add(report_of("agent", Deed::Look, "Kate"), start);
        log.add(report_of("agent", Deed::Type, "Kate"), start);
        log.add(report_of("agent", Deed::Look, "Kate"), later);
        let entries = log.entries();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].report.deed, Deed::Look);
        assert_eq!((entries[0].count, entries[0].first), (2, start));
        assert_eq!(entries[0].last, later);
        let kinds: Vec<Kind> = log.latest(later).iter().map(|(k, ..)| *k).collect();
        assert_eq!(kinds, [Kind::Sees, Kind::Acts]);
        log.clear();
        assert!(log.entries().is_empty());
    }

    #[test]
    fn what_goes_on_is_counted_once() {
        let mut log = Log::default();
        let start = SystemTime::UNIX_EPOCH;
        for second in 0..60 {
            let now = start + Duration::from_secs(second);
            log.add(report_of("recorder", Deed::Look, "Kate"), now);
        }
        assert_eq!(log.entries()[0].count, 1);
    }

    #[test]
    fn what_goes_on_is_now_until_it_ends() {
        let at = |second| SystemTime::UNIX_EPOCH + Duration::from_secs(second);
        let mut log = Log::default();
        for second in 0..=20 {
            log.add(report_of("recorder", Deed::Microphone, ""), at(second));
        }
        // Another begins and ends meanwhile.
        for second in 5..=10 {
            log.add(report_of("other", Deed::Microphone, ""), at(second));
        }
        let of = |log: &Log, second| {
            let (_, entry, now) = log.latest(at(second))[0];
            (entry.report.who.name.clone(), now)
        };
        assert_eq!(of(&log, 21), ("recorder".into(), true));
        assert!(!of(&log, 23).1);
        // Neither changes places while it goes on.
        assert_eq!(log.entries()[0].report.who.name, "other");

        // A key is over at once: it is news for a while.
        log.add(report_of("agent", Deed::Type, "Kate"), at(30));
        let key = log.entries()[0].clone();
        assert!(key.is_now(at(37)) && !key.is_now(at(38)));
        // So is a single picture.
        log.add(report_of("agent", Deed::Look, "Kate"), at(40));
        assert!(log.entries()[0].is_now(at(47)));
    }

    #[test]
    fn widgets_and_what_they_start_are_trusted() {
        let clock = Some(PathBuf::from("/opt/clock"));
        trust(4_000_001, clock.clone());
        let mut who = Party {
            pid: 4_000_001,
            program: clock.clone(),
            ..Party::default()
        };
        assert!(is_trusted(&who));
        // The number again, another program.
        who.program = Some("/opt/other".into());
        assert!(!is_trusted(&who));
        who.from = vec![Starter {
            pid: 4_000_001,
            program: clock,
            name: "clock".into(),
        }];
        assert!(is_trusted(&who));
        who.from.clear();
        who.program = std::env::current_exe()
            .ok()
            .map(|p| p.with_file_name("xstage"));
        assert!(is_trusted(&who));
    }

    #[test]
    fn repeats_wait() {
        let mut throttle = Throttle::default();
        assert!(throttle.passes(1));
        assert!(!throttle.passes(1));
        assert!(throttle.passes(2));
    }
}
