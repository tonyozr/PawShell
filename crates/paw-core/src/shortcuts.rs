//! Keyboard shortcuts with Super as the main key: which there are,
//! what they are set to, and what a key combination comes to in the app in
//! front. The platforms watch the keyboard (`paw_win32::win_key`,
//! `paw_x11::input`) and ask [`Keymap::find`]; this part knows no platform.
//!
//! The platform's own combinations (Windows: Super with the arrows, Space,
//! plus, minus, L) are not listed here and stay as they are.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::media_keys::MediaKey;

/// `[shortcuts]` in config.toml.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutsConfig {
    pub profile: Profile,
    /// Super with other letters and digits goes to the app as Ctrl.
    pub rest_to_app: bool,
    /// Programs that get every key as it is: other computers' screens.
    pub except: Vec<String>,
    /// What differs from the profile: an action's id and its combination,
    /// `quit = "Super+Q"`; empty for none.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keys: BTreeMap<String, String>,
}

impl Default for ShortcutsConfig {
    fn default() -> Self {
        let except = [
            "vmware",
            "vmplayer",
            "vmware-view",
            "vmconnect",
            "virtualboxvm",
            "mstsc",
            "msrdc",
            "remmina",
            "virt-viewer",
            "virt-manager",
        ];
        ShortcutsConfig {
            profile: Profile::Super,
            rest_to_app: true,
            except: except.map(String::from).into(),
            keys: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    /// Super is the main key: it copies, closes and quits.
    #[default]
    #[serde(alias = "mac")] // its first name, in configs already written
    Super,
    /// No shortcuts of the shell's.
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    SwitchWindows,
    NextWindow,
    Minimize,
    MinimizeAll,
    Hide,
    HideOthers,
    Zoom,
    Close,
    CloseWindow,
    CloseAll,
    Quit,
    Overview,
    AppWindows,
    ShowDesktop,
    Apps,
    Notifications,
    TaskManager,
    Lock,
    ScreenshotScreen,
    ScreenshotArea,
    ScreenshotTool,
    Copy,
    Cut,
    Paste,
    PastePlain,
    Undo,
    Redo,
    SelectAll,
    Find,
    FindNext,
    FindPrevious,
    DeleteToStart,
    Back,
    Forward,
    NextTab,
    PreviousTab,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Windows,
    System,
    Editing,
    Navigation,
}

impl Group {
    pub const ALL: [Group; 4] = [
        Group::Windows,
        Group::System,
        Group::Editing,
        Group::Navigation,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Group::Windows => "Windows and apps",
            Group::System => "System",
            Group::Editing => "Editing",
            Group::Navigation => "Tabs and pages",
        }
    }
}

pub struct Entry {
    pub action: Action,
    /// Its name in config.toml.
    pub id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// In the Super profile; empty for none.
    default: &'static str,
}

const fn entry(
    action: Action,
    id: &'static str,
    label: &'static str,
    group: Group,
    default: &'static str,
) -> Entry {
    Entry {
        action,
        id,
        label,
        group,
        default,
    }
}

/// Every action, in the order Settings lists them.
#[rustfmt::skip]
pub const ENTRIES: &[Entry] = &[
    entry(Action::SwitchWindows, "switch-windows", "Switch windows", Group::Windows, "Super+Tab"),
    entry(Action::NextWindow, "next-window", "Next window of the app", Group::Windows, "Super+`"),
    entry(Action::Minimize, "minimize", "Minimize", Group::Windows, "Super+M"),
    entry(Action::MinimizeAll, "minimize-all", "Minimize the app's windows", Group::Windows, "Super+Alt+M"),
    entry(Action::Hide, "hide", "Hide the app", Group::Windows, "Super+H"),
    entry(Action::HideOthers, "hide-others", "Hide the other apps", Group::Windows, "Super+Alt+H"),
    entry(Action::Zoom, "zoom", "Zoom", Group::Windows, "Super+Ctrl+F"),
    entry(Action::Close, "close", "Close the tab or window", Group::Windows, "Super+W"),
    entry(Action::CloseWindow, "close-window", "Close the window", Group::Windows, "Super+Shift+W"),
    entry(Action::CloseAll, "close-all", "Close the app's windows here", Group::Windows, "Super+Alt+W"),
    entry(Action::Quit, "quit", "Quit the app", Group::Windows, "Super+Q"),
    entry(Action::Overview, "overview", "All windows and desktops", Group::Windows, "Super+F3"),
    entry(Action::AppWindows, "app-windows", "The app's windows", Group::Windows, "Super+Ctrl+F3"),
    entry(Action::ShowDesktop, "show-desktop", "Show the desktop", Group::Windows, "Super+F11"),
    entry(Action::Apps, "apps", "Open Apps", Group::System, ""),
    entry(Action::Notifications, "notifications", "Notification Center", Group::System, ""),
    entry(Action::TaskManager, "task-manager", "Task Manager", Group::System, "Super+Alt+Esc"),
    entry(Action::Lock, "lock", "Lock the screen", Group::System, "Super+Ctrl+Q"),
    entry(Action::ScreenshotScreen, "screenshot-screen", "Take a picture of the screen", Group::System, "Super+Shift+3"),
    entry(Action::ScreenshotArea, "screenshot-area", "Take a picture of an area", Group::System, "Super+Shift+4"),
    entry(Action::ScreenshotTool, "screenshot-tool", "Screenshot tool", Group::System, "Super+Shift+5"),
    entry(Action::Copy, "copy", "Copy", Group::Editing, "Super+C"),
    entry(Action::Cut, "cut", "Cut", Group::Editing, "Super+X"),
    entry(Action::Paste, "paste", "Paste", Group::Editing, "Super+V"),
    entry(Action::PastePlain, "paste-plain", "Paste without formatting", Group::Editing, "Super+Alt+Shift+V"),
    entry(Action::Undo, "undo", "Undo", Group::Editing, "Super+Z"),
    entry(Action::Redo, "redo", "Redo", Group::Editing, "Super+Shift+Z"),
    entry(Action::SelectAll, "select-all", "Select all", Group::Editing, "Super+A"),
    entry(Action::Find, "find", "Find", Group::Editing, "Super+F"),
    entry(Action::FindNext, "find-next", "Find the next", Group::Editing, "Super+G"),
    entry(Action::FindPrevious, "find-previous", "Find the previous", Group::Editing, "Super+Shift+G"),
    entry(Action::DeleteToStart, "delete-to-start", "Delete to the start of the line", Group::Editing, "Super+Backspace"),
    entry(Action::Back, "back", "Back", Group::Navigation, "Super+["),
    entry(Action::Forward, "forward", "Forward", Group::Navigation, "Super+]"),
    entry(Action::NextTab, "next-tab", "Next tab", Group::Navigation, "Super+Shift+]"),
    entry(Action::PreviousTab, "previous-tab", "Previous tab", Group::Navigation, "Super+Shift+["),
];

impl Action {
    pub fn entry(self) -> &'static Entry {
        ENTRIES
            .iter()
            .find(|e| e.action == self)
            .expect("every action is listed")
    }

    /// With Shift as well it goes the other way round.
    fn turns_back(self) -> bool {
        matches!(self, Action::SwitchWindows | Action::NextWindow)
    }
}

/// A key, by its place on a US keyboard: the layout in use does not matter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// A letter (lowercase), a digit or a sign, as without Shift.
    Char(char),
    F(u8),
    Tab,
    Space,
    Enter,
    Esc,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    PrintScreen,
    Left,
    Right,
    Up,
    Down,
}

/// The signs a [`Key::Char`] may be.
pub const SIGNS: &str = "`-=[]\\;',./";

const NAMED: [(Key, &str); 16] = [
    (Key::Tab, "Tab"),
    (Key::Space, "Space"),
    (Key::Enter, "Enter"),
    (Key::Esc, "Esc"),
    (Key::Backspace, "Backspace"),
    (Key::Delete, "Delete"),
    (Key::Insert, "Insert"),
    (Key::Home, "Home"),
    (Key::End, "End"),
    (Key::PageUp, "PageUp"),
    (Key::PageDown, "PageDown"),
    (Key::PrintScreen, "PrintScreen"),
    (Key::Left, "Left"),
    (Key::Right, "Right"),
    (Key::Up, "Up"),
    (Key::Down, "Down"),
];

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Char(c) => write!(f, "{}", c.to_ascii_uppercase()),
            Key::F(n) => write!(f, "F{n}"),
            key => {
                let name = NAMED.iter().find(|(k, _)| k == key).map_or("", |n| n.1);
                f.write_str(name)
            }
        }
    }
}

impl FromStr for Key {
    type Err = String;

    fn from_str(text: &str) -> Result<Key, String> {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && (c.is_ascii_alphanumeric() || SIGNS.contains(c))
        {
            return Ok(Key::Char(c.to_ascii_lowercase()));
        }
        if let Some(n) = text.strip_prefix(['F', 'f']).and_then(|n| n.parse().ok())
            && (1..=24).contains(&n)
        {
            return Ok(Key::F(n));
        }
        let text = if text.eq_ignore_ascii_case("escape") {
            "Esc"
        } else {
            text
        };
        NAMED
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(text))
            .map(|(key, _)| *key)
            .ok_or_else(|| format!("no key is called “{text}”"))
    }
}

/// A key with those held.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub sup: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Key,
}

impl Chord {
    pub const fn new(key: Key) -> Chord {
        Chord {
            sup: false,
            ctrl: false,
            alt: false,
            shift: false,
            key,
        }
    }

    pub const fn ctrl(mut self) -> Chord {
        self.ctrl = true;
        self
    }

    pub const fn alt(mut self) -> Chord {
        self.alt = true;
        self
    }

    pub const fn shift(mut self) -> Chord {
        self.shift = true;
        self
    }

    /// Whether it can be a shortcut without taking a key from typing.
    pub fn is_shortcut(&self) -> bool {
        self.sup || self.ctrl || self.alt || matches!(self.key, Key::F(_))
    }
}

impl Chord {
    /// As menus show it: "⌃❖Q". Super is the diamond of four, as Unix
    /// keyboards have it.
    pub fn symbols(&self) -> String {
        let mut out = String::new();
        for (held, sign) in [
            (self.ctrl, '⌃'),
            (self.alt, '⌥'),
            (self.shift, '⇧'),
            (self.sup, SUPER),
        ] {
            if held {
                out.push(sign);
            }
        }
        let sign = match self.key {
            Key::Tab => '⇥',
            Key::Enter => '⏎',
            Key::Esc => '⎋',
            Key::Backspace => '⌫',
            Key::Delete => '⌦',
            Key::Left => '←',
            Key::Right => '→',
            Key::Up => '↑',
            Key::Down => '↓',
            key => {
                out.push_str(&key.to_string());
                return out;
            }
        };
        out.push(sign);
        out
    }
}

/// Super's sign.
pub const SUPER: char = '❖';

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.sup, "Super+"),
            (self.ctrl, "Ctrl+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if held {
                f.write_str(name)?;
            }
        }
        self.key.fmt(f)
    }
}

impl FromStr for Chord {
    type Err = String;

    fn from_str(text: &str) -> Result<Chord, String> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let key = parts.pop().unwrap_or_default().parse()?;
        let mut chord = Chord::new(key);
        for part in parts {
            match part.to_ascii_lowercase().as_str() {
                "super" | "win" | "meta" => chord.sup = true,
                "ctrl" | "control" => chord.ctrl = true,
                "alt" => chord.alt = true,
                "shift" => chord.shift = true,
                _ => return Err(format!("“{part}” is not a key to hold")),
            }
        }
        Ok(chord)
    }
}

impl ShortcutsConfig {
    /// What an action is set to.
    pub fn chord(&self, action: Action) -> Option<Chord> {
        let entry = action.entry();
        let text = self
            .keys
            .get(entry.id)
            .map_or(entry.default, String::as_str);
        if text.trim().is_empty() {
            return None;
        }
        match text.parse::<Chord>() {
            Ok(chord) if chord.is_shortcut() => Some(chord),
            Ok(_) => {
                log::warn!("shortcuts: {} = “{text}” has no key held", entry.id);
                None
            }
            Err(err) => {
                log::warn!("shortcuts: {}: {err}", entry.id);
                None
            }
        }
    }

    pub fn is_changed(&self, action: Action) -> bool {
        self.keys.contains_key(action.entry().id)
    }

    /// Sets an action; another one that had the combination loses it.
    pub fn set(&mut self, action: Action, chord: Option<Chord>) {
        if let Some(chord) = chord {
            for other in ENTRIES.iter().filter(|e| e.action != action) {
                if self.chord(other.action) == Some(chord) {
                    self.put(other, None);
                }
            }
        }
        self.put(action.entry(), chord);
    }

    /// Back to the profile's, taken from whatever has it now.
    pub fn reset(&mut self, action: Action) {
        self.set(action, action.entry().default.parse().ok());
    }

    fn put(&mut self, entry: &Entry, chord: Option<Chord>) {
        if chord == entry.default.parse().ok() {
            self.keys.remove(entry.id);
        } else {
            let text = chord.map(|c| c.to_string()).unwrap_or_default();
            self.keys.insert(entry.id.into(), text);
        }
    }
}

/// The app in front, as far as shortcuts differ in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppKind {
    Ordinary,
    /// Has tabs or documents that Ctrl+W closes.
    Tabbed,
    /// The file manager.
    Files,
    /// Ctrl+C interrupts there: its own keys have Shift too.
    Terminal,
    /// A terminal that knows only Ctrl+Insert and Shift+Insert.
    Console,
    /// Gets the keys as they are.
    Except,
}

/// What a combination comes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deed {
    /// The shell does it; `back`: with Shift, the other way round.
    Shell { action: Action, back: bool },
    /// Keys for the app, instead of those pressed.
    Keys(Vec<Chord>),
    /// Taken, and nothing done: it would do harm there.
    Nothing,
}

/// What a watch of the keyboard tells the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Super, pressed and released alone.
    Super,
    Action {
        action: Action,
        back: bool,
    },
    /// The combination asked for (see the watches' `record`).
    Recorded(Chord),
    /// A key for volume, brightness and the like.
    Media(MediaKey),
}

/// The settings, ready to be asked for every key.
#[derive(Clone, Debug, Default)]
pub struct Keymap {
    bound: HashMap<Chord, (Action, bool)>,
    rest_to_app: bool,
    except: Vec<String>,
}

impl Keymap {
    pub fn new(config: &ShortcutsConfig) -> Keymap {
        if config.profile == Profile::Off {
            return Keymap::default();
        }
        let mut bound = HashMap::new();
        for entry in ENTRIES {
            if let Some(chord) = config.chord(entry.action) {
                bound.entry(chord).or_insert((entry.action, false));
            }
        }
        for entry in ENTRIES.iter().filter(|e| e.action.turns_back()) {
            if let Some(chord) = config.chord(entry.action)
                && !chord.shift
            {
                let back = chord.shift();
                bound.entry(back).or_insert((entry.action, true));
            }
        }
        Keymap {
            bound,
            rest_to_app: config.rest_to_app,
            except: config.except.iter().map(|name| stem(name)).collect(),
        }
    }

    /// Whether the combination is one of ours, in some apps at least.
    pub fn knows(&self, chord: Chord) -> bool {
        self.bound.contains_key(&chord) || self.is_rest(chord)
    }

    /// Every combination known, for platforms that ask for each.
    pub fn chords(&self) -> Vec<Chord> {
        let mut all: Vec<Chord> = self.bound.keys().copied().collect();
        let signs = ('a'..='z').chain('0'..='9').chain(SIGNS.chars());
        for key in signs.map(Key::Char) {
            let mut chord = Chord::new(key);
            chord.sup = true;
            for chord in [chord, chord.shift()] {
                if self.is_rest(chord) && !self.bound.contains_key(&chord) {
                    all.push(chord);
                }
            }
        }
        all
    }

    /// Super with a key that is no action's, for the app as Ctrl. Not what
    /// systems have uses of their own for: L (Windows locks, whatever
    /// anyone does), plus and minus (the magnifier, dashes), the full stop
    /// and semicolon (emoji). Nor what an action was taken off: a habit
    /// must not quit things by Ctrl+Q.
    fn is_rest(&self, chord: Chord) -> bool {
        let Key::Char(c) = chord.key else {
            return false;
        };
        self.rest_to_app && chord.sup && !chord.ctrl && !chord.alt && !"lqhm=-.;`".contains(c)
    }

    /// What `chord` does in an app of this kind; `None`: it is not ours.
    pub fn find(&self, chord: Chord, app: AppKind) -> Option<Deed> {
        if app == AppKind::Except {
            return None;
        }
        if let Some(&(action, back)) = self.bound.get(&chord) {
            return Some(match keys(action, app) {
                Some(keys) if keys.is_empty() => Deed::Nothing,
                Some(keys) => Deed::Keys(keys),
                None => Deed::Shell { action, back },
            });
        }
        if !self.is_rest(chord) {
            return None;
        }
        let sent = Chord {
            sup: false,
            ..chord
        }
        .ctrl();
        Some(match app {
            // New tab, new window, settings. The others are the shell's
            // within (Ctrl+D ends it, Ctrl+S stops it).
            AppKind::Terminal => match chord.key {
                Key::Char('t' | 'n') if !chord.shift => Deed::Keys(vec![sent.shift()]),
                Key::Char(',') if !chord.shift => Deed::Keys(vec![sent]),
                _ => Deed::Nothing,
            },
            AppKind::Console => Deed::Nothing,
            _ => Deed::Keys(vec![sent]),
        })
    }

    /// The kind of an app, by its program's name (or X11 class).
    pub fn kind_of(&self, program: &str) -> AppKind {
        let name = stem(program);
        if self.except.contains(&name) {
            return AppKind::Except;
        }
        match name.as_str() {
            "windowsterminal"
            | "windowsterminalpreview"
            | "alacritty"
            | "wezterm-gui"
            | "org.wezfurlong.wezterm"
            | "kitty"
            | "hyper"
            | "tabby"
            | "ghostty"
            | "rio"
            | "com.mitchellh.ghostty"
            | "gnome-terminal"
            | "gnome-terminal-server"
            | "org.gnome.terminal"
            | "org.gnome.console"
            | "org.gnome.ptyxis"
            | "kgx"
            | "konsole"
            | "org.kde.konsole"
            | "xfce4-terminal"
            | "mate-terminal"
            | "lxterminal"
            | "qterminal"
            | "tilix"
            | "terminator" => AppKind::Terminal,
            "mintty" | "putty" | "kitty_portable" | "conhost" | "openconsole" | "xterm"
            | "uxterm" | "urxvt" | "st-256color" => AppKind::Console,
            "explorer" | "nautilus" | "org.gnome.nautilus" | "dolphin" | "org.kde.dolphin"
            | "thunar" | "nemo" | "caja" | "pcmanfm" | "pcmanfm-qt" => AppKind::Files,
            "chrome"
            | "google-chrome"
            | "chromium"
            | "chromium-browser"
            | "msedge"
            | "microsoft-edge"
            | "firefox"
            | "firefox-esr"
            | "librewolf"
            | "waterfox"
            | "zen"
            | "brave"
            | "brave-browser"
            | "opera"
            | "vivaldi"
            | "vivaldi-stable"
            | "arc"
            | "browser"
            | "code"
            | "code - insiders"
            | "codium"
            | "vscodium"
            | "cursor"
            | "windsurf"
            | "zed"
            | "notepad"
            | "notepad++"
            | "sublime_text"
            | "gedit"
            | "org.gnome.texteditor"
            | "kate"
            | "winword"
            | "excel"
            | "powerpnt"
            | "acrobat"
            | "acrord32"
            | "sumatrapdf"
            | "photoshop"
            | "illustrator"
            | "figma"
            | "gimp"
            | "idea64"
            | "pycharm64"
            | "webstorm64"
            | "clion64"
            | "rider64"
            | "goland64"
            | "rustrover64"
            | "phpstorm64"
            | "datagrip64"
            | "studio64" => AppKind::Tabbed,
            _ => AppKind::Ordinary,
        }
    }
}

/// A program's name without its ending, for comparing.
fn stem(name: &str) -> String {
    let name = name.trim().to_lowercase();
    name.strip_suffix(".exe").map(String::from).unwrap_or(name)
}

/// The keys that do an action in an app of this kind (none: it has no such
/// thing); `None` when the shell does it.
fn keys(action: Action, app: AppKind) -> Option<Vec<Chord>> {
    const fn key(c: char) -> Chord {
        Chord::new(Key::Char(c)).ctrl()
    }
    let terminal = app == AppKind::Terminal;
    let console = app == AppKind::Console;
    let in_terminal = terminal || console;
    let one = |chord: Chord| Some(vec![chord]);
    // The app's own, which a terminal's shell would take for something else.
    let plain = |chord: Chord| Some(if in_terminal { vec![] } else { vec![chord] });
    // Those terminals have with Shift too.
    let shifted = |c: char| one(if terminal { key(c).shift() } else { key(c) });
    match action {
        Action::Copy if console => one(Chord::new(Key::Insert).ctrl()),
        Action::Paste | Action::PastePlain if console => one(Chord::new(Key::Insert).shift()),
        Action::Copy => shifted('c'),
        Action::Paste => shifted('v'),
        Action::PastePlain => one(key('v').shift()),
        Action::SelectAll => shifted('a'),
        Action::Find => shifted('f'),
        Action::Cut => plain(key('x')),
        Action::Undo => plain(key('z')),
        Action::Redo => plain(key('y')),
        Action::FindNext => plain(Chord::new(Key::F(3))),
        Action::FindPrevious => plain(Chord::new(Key::F(3)).shift()),
        Action::DeleteToStart => match app {
            // To the Trash.
            AppKind::Files => one(Chord::new(Key::Delete)),
            _ if in_terminal => one(key('u')),
            _ => Some(vec![
                Chord::new(Key::Home).shift(),
                Chord::new(Key::Backspace),
            ]),
        },
        Action::Back => plain(Chord::new(Key::Left).alt()),
        Action::Forward => plain(Chord::new(Key::Right).alt()),
        Action::NextTab => one(Chord::new(Key::Tab).ctrl()),
        Action::PreviousTab => one(Chord::new(Key::Tab).ctrl().shift()),
        // Windows does that itself, into Pictures.
        Action::ScreenshotScreen if cfg!(windows) => one(Chord {
            sup: true,
            ..Chord::new(Key::PrintScreen)
        }),
        Action::Close => match app {
            AppKind::Terminal => one(key('w').shift()),
            AppKind::Tabbed | AppKind::Files => one(key('w')),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    fn find(text: &str, app: AppKind) -> Option<Deed> {
        Keymap::new(&ShortcutsConfig::default()).find(chord(text), app)
    }

    fn sent(text: &str) -> Option<Deed> {
        Some(Deed::Keys(vec![chord(text)]))
    }

    #[test]
    fn defaults_are_valid_and_differ() {
        let config = ShortcutsConfig::default();
        let mut seen = HashMap::new();
        for entry in ENTRIES {
            assert_eq!(entry.action.entry().id, entry.id);
            if entry.default.is_empty() {
                continue;
            }
            let chord = config.chord(entry.action).expect(entry.id);
            assert_eq!(chord.to_string(), entry.default);
            assert_eq!(seen.insert(chord, entry.id), None, "{chord} twice");
        }
    }

    #[test]
    fn names_go_both_ways() {
        for text in ["Super+Ctrl+Alt+Shift+Q", "Ctrl+`", "F12", "Super+PageUp"] {
            assert_eq!(chord(text).to_string(), text);
        }
        assert_eq!(chord("win + shift + 4"), chord("Super+Shift+4"));
        assert_eq!(chord("Super+Ctrl+Q").symbols(), "⌃❖Q");
        assert_eq!(chord("Super+Alt+Esc").symbols(), "⌥❖⎋");
        assert!("Super+Nope".parse::<Chord>().is_err());
        assert!("Hyper+A".parse::<Chord>().is_err());
        assert!("".parse::<Chord>().is_err());
    }

    #[test]
    fn copying_does_not_interrupt_a_terminal() {
        assert_eq!(find("Super+C", AppKind::Ordinary), sent("Ctrl+C"));
        assert_eq!(find("Super+C", AppKind::Terminal), sent("Ctrl+Shift+C"));
        assert_eq!(find("Super+C", AppKind::Console), sent("Ctrl+Insert"));
        assert_eq!(find("Super+V", AppKind::Console), sent("Shift+Insert"));
        // Ctrl+Z, Ctrl+D and Ctrl+S mean harm there.
        for text in ["Super+Z", "Super+D", "Super+S"] {
            assert_eq!(find(text, AppKind::Terminal), Some(Deed::Nothing));
            assert_eq!(find(text, AppKind::Console), Some(Deed::Nothing));
        }
    }

    #[test]
    fn the_rest_goes_to_the_app() {
        assert_eq!(find("Super+S", AppKind::Ordinary), sent("Ctrl+S"));
        assert_eq!(find("Super+Shift+T", AppKind::Tabbed), sent("Ctrl+Shift+T"));
        assert_eq!(find("Super+Alt+S", AppKind::Ordinary), None);
        let config = ShortcutsConfig {
            rest_to_app: false,
            ..Default::default()
        };
        let keymap = Keymap::new(&config);
        assert_eq!(keymap.find(chord("Super+S"), AppKind::Ordinary), None);
        assert!(keymap.find(chord("Super+C"), AppKind::Ordinary).is_some());
    }

    #[test]
    fn the_platforms_own_are_left_alone() {
        for text in [
            "Super+Left",
            "Super+Up",
            "Super+Down",
            "Super+Space",
            "Super+L",
            "Super+=",
            "Super+-",
            "Super+Shift+-",
            "Super+Ctrl+Left",
            "Super+.",
            "Super+Enter",
        ] {
            assert_eq!(find(text, AppKind::Ordinary), None, "{text}");
        }
    }

    #[test]
    fn other_computers_get_every_key() {
        let keymap = Keymap::new(&ShortcutsConfig::default());
        let kind = keymap.kind_of("VMware.exe");
        assert_eq!(kind, AppKind::Except);
        assert_eq!(keymap.find(chord("Super+Q"), kind), None);
    }

    #[test]
    fn closing_goes_by_the_app() {
        assert_eq!(find("Super+W", AppKind::Tabbed), sent("Ctrl+W"));
        let shell = |action, back| Some(Deed::Shell { action, back });
        assert_eq!(
            find("Super+W", AppKind::Ordinary),
            shell(Action::Close, false)
        );
        assert_eq!(
            find("Super+Shift+Tab", AppKind::Ordinary),
            shell(Action::SwitchWindows, true)
        );
    }

    #[test]
    fn settings_keep_only_what_differs() {
        let mut config = ShortcutsConfig::default();
        config.set(Action::Quit, Some(chord("Super+W")));
        assert_eq!(config.chord(Action::Quit), Some(chord("Super+W")));
        assert_eq!(config.chord(Action::Close), None);
        assert_eq!(config.keys.len(), 2);
        config.reset(Action::Close);
        assert_eq!(config.chord(Action::Quit), None);
        config.reset(Action::Quit);
        assert_eq!(config, ShortcutsConfig::default());
        // A mistake in one takes only that one.
        config.keys.insert("quit".into(), "Super+Whatever".into());
        config.keys.insert("no-such-thing".into(), "Super+J".into());
        assert_eq!(config.chord(Action::Quit), None);
        assert!(Keymap::new(&config).knows(chord("Super+C")));
    }

    #[test]
    fn off_is_off() {
        let config: ShortcutsConfig = toml::from_str("profile = \"mac\"").unwrap();
        assert_eq!(config.profile, Profile::Super);
        let config: ShortcutsConfig = toml::from_str("profile = \"off\"").unwrap();
        assert!(Keymap::new(&config).chords().is_empty());
        let all = Keymap::new(&ShortcutsConfig::default()).chords();
        assert!(all.contains(&chord("Super+S")) && all.contains(&chord("Super+Q")));
    }
}
