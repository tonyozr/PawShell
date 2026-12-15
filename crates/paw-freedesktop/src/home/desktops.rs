//! Which desktop environment is the user's home: the facts (which are
//! installed, which left traces of their session and when) and the choice
//! made from them (docs/DESKTOP-SETTINGS.md, "The home desktop").

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use paw_core::config::HomeDesktop;

/// A desktop whose settings PawShell can follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    Kde,
    Gnome,
}

impl Desktop {
    const ALL: [Desktop; 2] = [Desktop::Kde, Desktop::Gnome];

    /// Its name in `XDG_CURRENT_DESKTOP`.
    pub fn name(self) -> &'static str {
        match self {
            Desktop::Kde => "KDE",
            Desktop::Gnome => "GNOME",
        }
    }

    /// Its session entries (in `xsessions`, `wayland-sessions`).
    fn sessions(self) -> &'static [&'static str] {
        match self {
            Desktop::Kde => &[
                "plasma.desktop",
                "plasmax11.desktop",
                "plasmawayland.desktop",
            ],
            Desktop::Gnome => &[
                "gnome.desktop",
                "gnome-xorg.desktop",
                "gnome-wayland.desktop",
            ],
        }
    }

    /// Files only its session writes (its session manager or its shell,
    /// not its apps), relative to the config and the data folder.
    fn traces(self) -> &'static [(Base, &'static str)] {
        match self {
            Desktop::Kde => &[
                (Base::Config, "ksmserverrc"),
                (Base::Config, "plasma-org.kde.plasma.desktop-appletsrc"),
                (Base::Data, "kactivitymanagerd"),
            ],
            Desktop::Gnome => &[(Base::Data, "gnome-shell")],
        }
    }
}

#[derive(Clone, Copy)]
enum Base {
    Config,
    Data,
}

/// Where to look: the user's folders and the system's data folders.
#[derive(Clone, Debug)]
pub(super) struct Places {
    pub config: PathBuf,
    pub data: PathBuf,
    pub data_dirs: Vec<PathBuf>,
}

impl Places {
    pub(super) fn of_user() -> Option<Self> {
        Some(Self {
            config: dirs::config_dir()?,
            data: dirs::data_dir()?,
            data_dirs: crate::data_dirs(),
        })
    }
}

/// The home desktop and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Home {
    pub desktop: Option<Desktop>,
    pub reason: String,
}

fn installed(desktop: Desktop, places: &Places) -> bool {
    places.data_dirs.iter().any(|dir| {
        ["xsessions", "wayland-sessions"].iter().any(|kind| {
            desktop
                .sessions()
                .iter()
                .any(|name| dir.join(kind).join(name).is_file())
        })
    })
}

/// The newest of a desktop's traces.
fn trace(desktop: Desktop, places: &Places) -> Option<(SystemTime, PathBuf)> {
    desktop
        .traces()
        .iter()
        .map(|(base, name)| match base {
            Base::Config => places.config.join(name),
            Base::Data => places.data.join(name),
        })
        .filter_map(|path| Some((modified(&path)?, path)))
        .max()
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The home desktop: as set, or (`auto`) the installed desktop whose
/// session ran last, or the only one installed.
pub(super) fn choose(setting: HomeDesktop, places: &Places) -> Home {
    let set = |desktop: Option<Desktop>| Home {
        desktop,
        reason: "set in config.toml".into(),
    };
    match setting {
        HomeDesktop::Kde => return set(Some(Desktop::Kde)),
        HomeDesktop::Gnome => return set(Some(Desktop::Gnome)),
        HomeDesktop::None => return set(None),
        HomeDesktop::Auto => {}
    }
    let installed: Vec<Desktop> = Desktop::ALL
        .into_iter()
        .filter(|d| installed(*d, places))
        .collect();
    let last = installed
        .iter()
        .filter_map(|d| Some((trace(*d, places)?, *d)))
        .max_by_key(|((when, _), _)| *when);
    if let Some(((when, path), desktop)) = last {
        let when: chrono_less::Stamp = when.into();
        return Home {
            desktop: Some(desktop),
            reason: format!("its session ran last ({}, {when})", path.display()),
        };
    }
    match installed.as_slice() {
        [only] => Home {
            desktop: Some(*only),
            reason: "the only desktop installed".into(),
        },
        [] => Home {
            desktop: None,
            reason: "no desktop installed".into(),
        },
        _ => Home {
            desktop: None,
            reason: "several desktops installed, none has run".into(),
        },
    }
}

/// A modification time as UTC `YYYY-MM-DD HH:MM`, for the log.
mod chrono_less {
    pub struct Stamp(u64);

    impl From<std::time::SystemTime> for Stamp {
        fn from(time: std::time::SystemTime) -> Self {
            Stamp(
                time.duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            )
        }
    }

    impl std::fmt::Display for Stamp {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let (days, secs) = (self.0 / 86400, self.0 % 86400);
            // Civil date from days since 1970-01-01 (Howard Hinnant's).
            let z = days as i64 + 719468;
            let era = z.div_euclid(146097);
            let doe = z - era * 146097;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let day = doy - (153 * mp + 2) / 5 + 1;
            let month = if mp < 10 { mp + 3 } else { mp - 9 };
            let year = yoe + era * 400 + i64::from(month <= 2);
            write!(
                f,
                "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
                secs / 3600,
                secs % 3600 / 60
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    struct Scene {
        root: PathBuf,
        places: Places,
    }

    impl Scene {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("paw-home-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let places = Places {
                config: root.join("config"),
                data: root.join("data"),
                data_dirs: vec![root.join("share")],
            };
            Scene { root, places }
        }

        fn install(&self, session: &str) {
            let dir = self.places.data_dirs[0].join("xsessions");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(session), b"").unwrap();
        }

        /// A trace `age` seconds old.
        fn trace(&self, base: &str, name: &str, age: u64) {
            let path = self.root.join(base).join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
            let when = SystemTime::now() - Duration::from_secs(age);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        }

        fn home(&self) -> Option<Desktop> {
            choose(HomeDesktop::Auto, &self.places).desktop
        }
    }

    impl Drop for Scene {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn only_kde() {
        let s = Scene::new("kde");
        s.install("plasmax11.desktop");
        s.trace("config", "ksmserverrc", 100);
        assert_eq!(s.home(), Some(Desktop::Kde));
    }

    #[test]
    fn gnome_newer_than_kde() {
        let s = Scene::new("newer");
        s.install("plasma.desktop");
        s.install("gnome.desktop");
        s.trace("config", "ksmserverrc", 1000);
        s.trace("data", "gnome-shell/x", 10);
        assert_eq!(s.home(), Some(Desktop::Gnome));
    }

    #[test]
    fn traces_of_a_desktop_no_longer_installed() {
        let s = Scene::new("gone");
        s.install("gnome.desktop");
        s.trace("config", "ksmserverrc", 10);
        // GNOME: the only one installed.
        assert_eq!(s.home(), Some(Desktop::Gnome));
    }

    #[test]
    fn no_traces() {
        let s = Scene::new("none");
        s.install("plasma.desktop");
        assert_eq!(s.home(), Some(Desktop::Kde));
        s.install("gnome-xorg.desktop");
        assert_eq!(s.home(), None);
        // Window-manager sessions named after a desktop are not it.
        let only = Scene::new("openbox");
        only.install("openbox-kde.desktop");
        assert_eq!(only.home(), None);
    }

    #[test]
    fn config_wins() {
        let s = Scene::new("config");
        s.install("plasma.desktop");
        s.trace("config", "ksmserverrc", 10);
        assert_eq!(
            choose(HomeDesktop::Gnome, &s.places).desktop,
            Some(Desktop::Gnome)
        );
        assert_eq!(choose(HomeDesktop::None, &s.places).desktop, None);
    }

    #[test]
    fn stamps() {
        let t = std::time::UNIX_EPOCH + Duration::from_secs(1_797_286_620);
        assert_eq!(
            chrono_less::Stamp::from(t).to_string(),
            "2026-12-14 22:17 UTC"
        );
    }
}
