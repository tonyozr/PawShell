//! Tray icons kept in Control Center: how to start them again, as
//! [`crate::widgets`] remembers dockapps. Dragging a status icon into
//! Control Center records its command; the shell starts it when it is
//! not already up after sign-in.

use serde::{Deserialize, Serialize};

/// The program behind a status item, by its file name (`tray:steam.exe#1`
/// → `steam.exe`): what `session.startup_blocked` lists. `None` for the
/// shell's own items, and for icons named by something other than a file
/// (X clients, status notifiers, a program not known).
pub fn program_of(key: &str) -> Option<&str> {
    let (program, _) = key.strip_prefix("tray:")?.rsplit_once('#')?;
    is_program(program).then_some(program)
}

fn is_program(name: &str) -> bool {
    !(name.is_empty()
        || name == "unknown"
        || name.starts_with("xembed:")
        || name.starts_with("sni:"))
}

/// `session.startup_blocked` as read. Versions up to 0.2.5 wrote programs
/// dropped on the Trash as `tray:steam.exe`, which matched nothing.
pub(crate) fn read_blocked<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> Result<Vec<String>, D::Error> {
    let mut programs: Vec<String> = Vec::new();
    for name in Vec::<String>::deserialize(from)? {
        let name = match name.strip_prefix("tray:") {
            Some(program) if !is_program(program) => continue,
            Some(program) => program.to_string(),
            None => name,
        };
        if !programs.iter().any(|p| p.eq_ignore_ascii_case(&name)) {
            programs.push(name);
        }
    }
    Ok(programs)
}

/// A tray app whose icon lives in Control Center or in a group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrayCompanion {
    /// The status item's key in the menu bar / Control Center
    /// (`tray:…`, see [`crate::TrayIcon::key`]).
    pub key: String,
    /// How to start it; empty: started by someone else (only remembered
    /// for its place in Control Center).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Name shown on the tile. The program's own is written here when the
    /// icon is first kept; edited, the edited one is shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Started with the shell, in Control Center; `false` there keeps it
    /// from that. Not written for an icon in a group: those never are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autostart: Option<bool>,
}

impl TrayCompanion {
    /// May the shell start it, where that is done at all?
    pub fn autostarts(&self) -> bool {
        self.autostart != Some(false)
    }

    /// Makes `autostart` fit where the icon is kept: `starts` in Control
    /// Center, where a `false` of the user's stays. Returns whether it
    /// changed.
    fn settle(&mut self, starts: bool) -> bool {
        let fits = starts.then(|| self.autostarts());
        std::mem::replace(&mut self.autostart, fits) != fits
    }
}

/// The display-name fallback for an executable: its file name, first
/// letter uppercased (`paw-theme.exe` → `Paw-theme`).
fn file_stem_title(command: &[String]) -> String {
    let Some(stem) = command
        .first()
        .and_then(|path| std::path::Path::new(path).file_stem())
    else {
        return String::new();
    };
    let stem = stem.to_string_lossy();
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// The tray companions kept in `config.toml` as `[[tray]]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrayCompanionsFile {
    #[serde(default, rename = "tray")]
    pub trays: Vec<TrayCompanion>,
}

impl TrayCompanionsFile {
    /// The companions kept, and whether none ever were (the first run: no
    /// `tray` in `config.toml`).
    pub fn load() -> (TrayCompanionsFile, bool) {
        let config = crate::config::Config::load().unwrap_or_else(|err| {
            log::error!("{err:#}; no tray companions");
            crate::config::Config::default()
        });
        match config.trays {
            Some(trays) => (TrayCompanionsFile { trays }, false),
            None => (TrayCompanionsFile::default(), true),
        }
    }

    /// Into `config.toml` as it is now (it may have been edited).
    pub fn save(&self) -> anyhow::Result<()> {
        let mut config = crate::config::Config::load()?;
        config.trays = Some(self.trays.clone());
        config.save()
    }

    pub fn get(&self, key: &str) -> Option<&TrayCompanion> {
        self.trays.iter().find(|t| t.key == key)
    }

    /// The name to show on the tile, when one is kept.
    pub fn title(&self, key: &str) -> Option<&str> {
        self.get(key)
            .map(|t| t.title.as_str())
            .filter(|t| !t.trim().is_empty())
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut TrayCompanion> {
        self.trays.iter_mut().find(|t| t.key == key)
    }

    /// Makes every `autostart` fit where its icon is kept. Returns whether
    /// anything changed.
    pub fn settle(&mut self, starts: impl Fn(&str) -> bool) -> bool {
        self.trays.iter_mut().fold(false, |changed, tray| {
            let starts = starts(&tray.key);
            tray.settle(starts) || changed
        })
    }

    /// Remembers (or refreshes) a companion for a tray icon kept in Control
    /// Center (it `starts` with the shell) or in a group. Returns whether
    /// the file changed.
    pub fn remember(
        &mut self,
        key: &str,
        command: Vec<String>,
        title: impl Into<String>,
        starts: bool,
    ) -> bool {
        let title = title.into();
        if let Some(existing) = self.get_mut(key) {
            let mut changed = false;
            if existing.command.is_empty() && !command.is_empty() {
                existing.command = command;
                changed = true;
            }
            // The name comes from the program. Fill an empty one, and
            // replace the file-name fallback (what the shell uses when the
            // program has no description of its own).
            if !title.is_empty()
                && existing.title != title
                && (existing.title.is_empty()
                    || file_stem_title(&existing.command) == existing.title)
            {
                existing.title = title;
                changed = true;
            }
            return existing.settle(starts) || changed;
        }
        self.trays.push(TrayCompanion {
            key: key.to_string(),
            command,
            title,
            autostart: starts.then_some(true),
        });
        true
    }

    /// Forgets a companion when its icon leaves Control Center.
    pub fn forget(&mut self, key: &str) -> bool {
        let before = self.trays.len();
        self.trays.retain(|t| t.key != key);
        self.trays.len() != before
    }
}

/// Built-in demo: light/dark theme toggle, shipped next to the shell.
pub const THEME_DEMO: BuiltInTray = BuiltInTray {
    // Windows notification-area key (uid 1, no GUID).
    #[cfg(windows)]
    key: "tray:paw-theme.exe#1",
    // StatusNotifierItem id + path.
    #[cfg(not(windows))]
    key: "tray:sni:paw-theme#/StatusNotifierItem",
    title: "Appearance",
    program: "paw-theme",
};

/// XStage, the stage manager: an X client, so its icon is an XEmbed one of
/// our X server on every platform.
pub const XSTAGE: BuiltInTray = BuiltInTray {
    key: "tray:xembed:XStage#xstage",
    title: "XStage",
    program: "xstage",
};

/// Hot corners, an X client as well.
pub const HOT_CORNERS: BuiltInTray = BuiltInTray {
    key: "tray:xembed:HotCorners#paw-corners",
    title: "Hot Corners",
    program: "paw-corners",
};

/// The tray apps shipped next to the shell, each put in Control Center once.
pub const BUILT_IN: [&BuiltInTray; 3] = [&THEME_DEMO, &XSTAGE, &HOT_CORNERS];

/// Those to put in Control Center now: not `offered` before. The theme demo
/// is older than that list: only the `first_run` puts it there.
pub fn to_offer(offered: &[String], first_run: bool) -> Vec<&'static BuiltInTray> {
    BUILT_IN
        .into_iter()
        .filter(|b| !offered.iter().any(|o| o == b.program))
        .filter(|b| first_run || b.key != THEME_DEMO.key)
        .collect()
}

/// A tray companion that comes with PawShell.
pub struct BuiltInTray {
    pub key: &'static str,
    pub title: &'static str,
    pub program: &'static str,
}

impl BuiltInTray {
    /// An X client: it has nowhere to run without our X server.
    pub fn needs_x(&self) -> bool {
        self.key.starts_with("tray:xembed:")
    }

    /// How it is started: the program next to the shell, when it is there.
    pub fn command(&self) -> Option<Vec<String>> {
        let name = format!("{}{}", self.program, std::env::consts::EXE_SUFFIX);
        let path = std::env::current_exe().ok()?.parent()?.join(name);
        path.exists()
            .then(|| vec![path.to_string_lossy().into_owned()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_tiles_are_offered_once() {
        let programs = |offered: &[&str], first_run| -> Vec<&str> {
            let offered: Vec<String> = offered.iter().map(|o| o.to_string()).collect();
            let offer = to_offer(&offered, first_run);
            offer.iter().map(|b| b.program).collect()
        };
        assert_eq!(programs(&[], true), ["paw-theme", "xstage", "paw-corners"]);
        // An update of a PawShell that had only the theme demo.
        assert_eq!(programs(&[], false), ["xstage", "paw-corners"]);
        assert_eq!(programs(&["xstage"], false), ["paw-corners"]);
        assert!(programs(&["xstage", "paw-corners"], false).is_empty());
    }

    #[test]
    fn programs_of_status_items() {
        assert_eq!(program_of("tray:steam.exe#1"), Some("steam.exe"));
        assert_eq!(program_of("tray:c#.exe#{3d42}"), Some("c#.exe"));
        for key in [
            "tray:unknown#1051",
            "tray:#1",
            XSTAGE.key,
            "tray:sni:paw-theme#/StatusNotifierItem",
            "pawshell:volume",
            "group:1",
        ] {
            assert_eq!(program_of(key), None, "{key}");
        }
    }

    #[test]
    fn programs_blocked_by_older_versions() {
        let config: crate::config::Config = toml::from_str(
            r#"
            [session]
            startup_blocked = ["a.exe", "tray:A.exe", "tray:b.exe", "tray:xembed:dusk"]
            "#,
        )
        .unwrap();
        assert_eq!(config.session.startup_blocked, ["a.exe", "b.exe"]);
    }

    #[test]
    fn an_edited_title_is_kept() {
        let mut file = TrayCompanionsFile::default();
        let command = vec!["/bin/xstage".to_string()];
        assert_eq!(file.title(XSTAGE.key), None);
        file.remember(XSTAGE.key, command.clone(), "XStage", true);
        assert_eq!(file.title(XSTAGE.key), Some("XStage"));
        file.get_mut(XSTAGE.key).unwrap().title = "Stage Manager".into();
        assert!(!file.remember(XSTAGE.key, command, "XStage", true));
        assert_eq!(file.title(XSTAGE.key), Some("Stage Manager"));
        file.get_mut(XSTAGE.key).unwrap().title.clear();
        assert_eq!(file.title(XSTAGE.key), None);
    }

    #[test]
    fn autostart_is_control_centers() {
        let mut file = TrayCompanionsFile::default();
        let command = vec!["/bin/demo".to_string()];
        let text = |file: &TrayCompanionsFile| toml::to_string(file).unwrap();
        // In a group: all but `autostart`.
        file.remember("a", command.clone(), "A", false);
        assert!(text(&file).contains("/bin/demo") && !text(&file).contains("autostart"));
        // Into Control Center and back.
        assert!(file.remember("a", command.clone(), "A", true));
        assert!(text(&file).contains("autostart = true"));
        assert!(file.remember("a", command.clone(), "A", false));
        assert_eq!(file.trays[0].autostart, None);
        // Turned off by the user in Control Center, it stays off.
        file.trays[0].autostart = Some(false);
        assert!(!file.remember("a", command, "A", true));
        assert!(!file.trays[0].autostarts());
        // Written by hand without it: started.
        let mut file: TrayCompanionsFile = toml::from_str("[[tray]]\nkey = \"b\"").unwrap();
        assert!(file.trays[0].autostarts());
        // Older files say `true` in groups too.
        file.trays[0].autostart = Some(true);
        assert!(file.settle(|_| false));
        assert!(!file.settle(|_| false));
        assert_eq!(file.trays[0].autostart, None);
    }

    #[test]
    fn remember_and_forget() {
        let mut file = TrayCompanionsFile::default();
        assert!(file.remember("tray:demo.exe#1", vec!["/bin/demo".into()], "My demo", true));
        assert_eq!(file.trays.len(), 1);
        // A name that is not the file-name fallback stays.
        assert!(!file.remember("tray:demo.exe#1", vec!["/bin/other".into()], "Other", true));
        assert_eq!(file.trays[0].command, vec!["/bin/demo".to_string()]);
        assert_eq!(file.trays[0].title, "My demo");
        // The file-name fallback is replaced once the program names itself.
        assert!(file.remember(
            "tray:paw-theme.exe#1",
            vec!["/usr/bin/paw-theme".into()],
            "Paw-theme",
            true,
        ));
        assert!(file.remember(
            "tray:paw-theme.exe#1",
            vec!["/usr/bin/other".into()],
            "Appearance",
            true,
        ));
        assert_eq!(file.trays[1].title, "Appearance");
        assert_eq!(
            file.trays[1].command,
            vec!["/usr/bin/paw-theme".to_string()]
        );
        assert!(file.forget("tray:demo.exe#1"));
        assert!(file.forget("tray:paw-theme.exe#1"));
        assert!(file.trays.is_empty());
    }
}
