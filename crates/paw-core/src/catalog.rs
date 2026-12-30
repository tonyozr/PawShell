//! The installed apps as the Apps window lists them: how much each is
//! used, where it is in the system's menu, what kind it is, and which ones
//! the user has hidden.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::AppEntry;

/// The installed apps and what the platform knows of them, by target.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Installed {
    pub apps: Vec<AppEntry>,
    /// More is used more. Those never started, or not known to have been,
    /// are missing.
    pub usage: HashMap<PathBuf, f32>,
    /// The folders an app is in, the outermost first: the Start menu's on
    /// Windows, elsewhere those the menu makes of the categories.
    pub folders: HashMap<PathBuf, Vec<String>>,
    pub categories: HashMap<PathBuf, Category>,
    /// The files that put them in the menu, where those are not the targets.
    pub shortcuts: HashMap<PathBuf, PathBuf>,
    /// What uninstalls them; those that cannot be are missing. Never kept:
    /// what was right last time may remove something else now.
    #[serde(skip)]
    pub removals: HashMap<PathBuf, Removal>,
}

/// How to uninstall an app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    /// What is uninstalled, as the system names it: it may be more than the
    /// app.
    pub name: String,
    pub by: Remover,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Remover {
    /// The program's own uninstaller.
    Program { program: String, arguments: String },
    /// The system, by the full name of a package.
    Package(String),
}

/// The kinds of apps: the main categories of the freedesktop menu
/// specification, the rarer ones joined to their neighbours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Category {
    Internet,
    Office,
    Media,
    Graphics,
    Games,
    Development,
    Education,
    Utilities,
    System,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Internet,
        Category::Office,
        Category::Media,
        Category::Graphics,
        Category::Games,
        Category::Development,
        Category::Education,
        Category::Utilities,
        Category::System,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Category::Internet => "Internet",
            Category::Office => "Office",
            Category::Media => "Music & Video",
            Category::Graphics => "Graphics",
            Category::Games => "Games",
            Category::Development => "Development",
            Category::Education => "Education",
            Category::Utilities => "Utilities",
            Category::System => "System",
        }
    }

    /// By the `Categories` of a desktop entry. An entry may name several
    /// main ones; the ones that say most win (a game of the education
    /// menu is a game, and nearly everything calls itself a utility).
    pub fn of_desktop_entry(categories: &[&str]) -> Option<Category> {
        const MAIN: [(&str, Category); 12] = [
            ("Game", Category::Games),
            ("Development", Category::Development),
            ("Settings", Category::System),
            ("System", Category::System),
            ("Education", Category::Education),
            ("Science", Category::Education),
            ("Graphics", Category::Graphics),
            ("AudioVideo", Category::Media),
            ("Audio", Category::Media),
            ("Video", Category::Media),
            ("Office", Category::Office),
            ("Network", Category::Internet),
        ];
        MAIN.iter()
            .find(|(name, _)| categories.contains(name))
            .map(|(_, category)| *category)
            .or_else(|| {
                categories
                    .contains(&"Utility")
                    .then_some(Category::Utilities)
            })
    }
}

/// The Apps window's settings, and what is hidden in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppsConfig {
    /// Put the apps used more first; else they are by name.
    pub frequent: bool,
    /// Find files by their names, too.
    pub files: bool,
    /// Apps not shown, by what starts them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    /// Folders of the menu whose apps are not shown, those of the folders
    /// in them included: `Windows Kits`, `Games/Arcade`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_folders: Vec<String>,
}

impl Default for AppsConfig {
    fn default() -> Self {
        Self {
            frequent: true,
            files: true,
            hidden: Vec::new(),
            hidden_folders: Vec::new(),
        }
    }
}

/// Why an app is not shown, and what to undo to have it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hidden {
    App,
    /// It is in this folder (as in `hidden_folders`).
    Folder(String),
}

/// A folder as it is written in the config: its names from the outermost.
pub fn folder_key(path: &[String]) -> String {
    path.join("/")
}

impl AppsConfig {
    pub fn is_hidden(&self, target: &Path, folders: &[String]) -> Option<Hidden> {
        let target = target.to_string_lossy();
        if self.hidden.iter().any(|h| h.eq_ignore_ascii_case(&target)) {
            return Some(Hidden::App);
        }
        (1..=folders.len())
            .map(|depth| folder_key(&folders[..depth]))
            .find(|key| self.hidden_folders.iter().any(|h| h == key))
            .map(Hidden::Folder)
    }

    pub fn set_app_hidden(&mut self, target: &Path, hidden: bool) {
        let target = target.to_string_lossy();
        self.hidden.retain(|h| !h.eq_ignore_ascii_case(&target));
        if hidden {
            self.hidden.push(target.into_owned());
        }
    }

    pub fn set_folder_hidden(&mut self, key: &str, hidden: bool) {
        self.hidden_folders.retain(|h| h != key);
        if hidden {
            self.hidden_folders.push(key.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_apps_and_folders_of_any_depth() {
        let path = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut config = AppsConfig::default();
        let app = Path::new("shell:AppsFolder\\Some.App");
        let inner = path(&["Kits", "Tools"]);
        assert_eq!(config.is_hidden(app, &inner), None);

        config.set_folder_hidden("Kits/Tools", true);
        assert_eq!(
            config.is_hidden(app, &inner),
            Some(Hidden::Folder("Kits/Tools".into()))
        );
        assert_eq!(config.is_hidden(app, &path(&["Kits"])), None);
        assert_eq!(config.is_hidden(app, &path(&["Tools"])), None);

        config.set_folder_hidden("Kits/Tools", false);
        config.set_folder_hidden("Kits", true);
        assert_eq!(
            config.is_hidden(app, &inner),
            Some(Hidden::Folder("Kits".into()))
        );

        config.set_app_hidden(app, true);
        config.set_app_hidden(app, true);
        assert_eq!(config.hidden.len(), 1);
        assert_eq!(config.is_hidden(app, &[]), Some(Hidden::App));
        config.set_app_hidden(app, false);
        assert_eq!(config.is_hidden(app, &[]), None);
    }

    #[test]
    fn categories_of_desktop_entries() {
        let of = Category::of_desktop_entry;
        assert_eq!(
            of(&["GTK", "Network", "WebBrowser"]),
            Some(Category::Internet)
        );
        assert_eq!(
            of(&["Utility", "Development", "IDE"]),
            Some(Category::Development)
        );
        assert_eq!(of(&["Utility", "TextEditor"]), Some(Category::Utilities));
        assert_eq!(of(&["Education", "Game"]), Some(Category::Games));
        assert_eq!(of(&["X-Something"]), None);
    }
}
