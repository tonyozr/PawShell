//! Menu model shared by backends (an app's global menu) and the shell's own
//! menus. Rendering is the UI's business.

#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    pub label: String,
    /// Keyboard shortcut as text ("Ctrl+S"), shown right-aligned.
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub checked: bool,
    pub kind: MenuItemKind,
    /// A picture before the label (where the check mark goes).
    pub icon: Option<MenuIcon>,
    /// Shown in its place while Alt (Option) is held: Quit becomes Force
    /// Quit, as on the Mac.
    pub alternate: Option<Box<MenuItem>>,
    /// Runs only after the row is held down. A click that lets go does nothing.
    pub hold: bool,
}

/// Pictures a menu row can show: the UI knows how to draw them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuIcon {
    Paw,
    /// The row stands for this file: its icon is shown, and the row can be
    /// dragged out to other programs.
    File(std::path::PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuItemKind {
    /// Chosen by the user: the id goes back to whoever built the menu.
    Command(u64),
    Submenu(Vec<MenuItem>),
    Separator,
}

impl MenuItem {
    pub fn command(label: impl Into<String>, id: u64) -> Self {
        MenuItem {
            label: label.into(),
            shortcut: None,
            enabled: true,
            checked: false,
            kind: MenuItemKind::Command(id),
            icon: None,
            alternate: None,
            hold: false,
        }
    }

    pub fn submenu(label: impl Into<String>, items: Vec<MenuItem>) -> Self {
        MenuItem {
            label: label.into(),
            shortcut: None,
            enabled: true,
            checked: false,
            kind: MenuItemKind::Submenu(items),
            icon: None,
            alternate: None,
            hold: false,
        }
    }

    pub fn separator() -> Self {
        MenuItem {
            label: String::new(),
            shortcut: None,
            enabled: false,
            checked: false,
            kind: MenuItemKind::Separator,
            icon: None,
            alternate: None,
            hold: false,
        }
    }

    pub fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn icon(mut self, icon: MenuIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn shortcut_if(mut self, shortcut: Option<String>) -> Self {
        self.shortcut = shortcut.or(self.shortcut);
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    pub fn alternate(mut self, alternate: MenuItem) -> Self {
        self.alternate = Some(Box::new(alternate));
        self
    }

    /// The row runs only once it has been held down (shut down, restart).
    pub fn hold(mut self) -> Self {
        self.hold = true;
        self
    }

    /// Puts the alternate in its place (and itself as the alternate).
    pub fn swap_alternate(&mut self) {
        if let Some(alternate) = self.alternate.take() {
            let original = std::mem::replace(self, *alternate);
            self.alternate = Some(Box::new(original));
        }
    }

    pub fn is_selectable(&self) -> bool {
        self.enabled && !matches!(self.kind, MenuItemKind::Separator)
    }
}

/// What happens when a top-level title of an app's menu bar is opened.
#[derive(Clone, Debug)]
pub enum MenuOpen {
    /// Show these items.
    Items(Vec<MenuItem>),
    /// The title was a command by itself and has been invoked.
    Invoked,
    /// Nothing to show (the menu went away).
    Nothing,
}

/// A menu command as found by menu search ("Help → Search" on macOS):
/// where it lives and how to run it.
#[derive(Clone, Debug)]
pub struct MenuSearchEntry {
    pub label: String,
    /// Titles leading to it: `["File", "Export"]`.
    pub path: Vec<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub command: u64,
}

/// Collects every command of `items` (recursively), under `path`.
pub fn collect_search_entries(
    items: &[MenuItem],
    path: &mut Vec<String>,
    out: &mut Vec<MenuSearchEntry>,
) {
    for item in items {
        match &item.kind {
            MenuItemKind::Command(id) => out.push(MenuSearchEntry {
                label: item.label.clone(),
                path: path.clone(),
                shortcut: item.shortcut.clone(),
                enabled: item.enabled,
                command: *id,
            }),
            MenuItemKind::Submenu(children) => {
                path.push(item.label.clone());
                collect_search_entries(children, path, out);
                path.pop();
            }
            MenuItemKind::Separator => {}
        }
    }
}

/// What a backend can find about an app beyond its own menu bar, for the
/// menus the shell adds (the app menu, Window, Help): never left empty.
#[derive(Clone, Debug, Default)]
pub struct MenuExtras {
    /// Commands the app put in its window menu (the one under the title
    /// bar icon; Windows' "system menu"), beyond the standard ones:
    /// Chrome's "New tab", "Task manager"...
    pub window_commands: Vec<MenuItem>,
    /// Tasks the app offers from its taskbar/dock icon (jump list tasks:
    /// "New window", "New InPrivate window"...).
    pub tasks: Vec<MenuItem>,
    /// Documents and places the app was used with lately (jump list
    /// categories), as submenus by category.
    pub recent: Vec<MenuItem>,
    pub info: AppInfo,
}

/// About the program behind a window.
#[derive(Clone, Debug, Default)]
pub struct AppInfo {
    pub path: Option<std::path::PathBuf>,
    pub description: Option<String>,
    pub version: Option<String>,
    pub publisher: Option<String>,
    pub copyright: Option<String>,
}
