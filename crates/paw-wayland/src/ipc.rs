//! What the shell and the compositor say to each other: a line of JSON
//! each way, a [`Request`] and its [`Reply`]. Pixels follow the reply's
//! line as they are. After [`Request::Watch`] the connection only brings
//! [`Event`]s, a line each.
//!
//! All places are in the compositor's logical coordinates, across outputs.

use paw_core::gestures::Swipe;
use serde::{Deserialize, Serialize};

/// The environment variable with the socket's path.
pub const SOCKET: &str = "PAWLAND_SOCKET";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }

    pub fn middle(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub id: u32,
    /// The connector ("DP-1").
    pub name: String,
    pub rect: Rect,
    pub scale: f64,
    pub primary: bool,
}

/// Where a window's menu bar is on D-Bus, as its app told.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppMenu {
    /// A `com.canonical.dbusmenu` menu: bus name and object path.
    pub dbusmenu: Option<(String, String)>,
    pub gtk: Option<GtkMenu>,
}

/// GTK's: the app's bus name and its objects there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GtkMenu {
    pub bus_name: String,
    pub menubar_path: Option<String>,
    pub app_menu_path: Option<String>,
    pub application_path: Option<String>,
    pub window_path: Option<String>,
}

/// An application window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub id: u64,
    pub title: String,
    pub app_id: String,
    pub pid: i32,
    /// Its `wl_surface`'s number in its client's connection: with `pid`,
    /// how a client knows its own.
    pub surface: u32,
    /// The visible frame, title bar and all.
    pub rect: Rect,
    /// The app's own part of `rect`, below our title bar.
    pub inside: Rect,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub desktop: u32,
    #[serde(default)]
    pub menu: AppMenu,
}

/// What a panel of the shell's is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelKind {
    /// The wallpaper, with the menu bar.
    Desktop,
    Dock,
}

/// The desktop or the dock of an output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Panel {
    /// Numbered with the windows, for [`Request::Capture`].
    pub id: u64,
    pub kind: PanelKind,
    pub pid: i32,
    pub rect: Rect,
}

/// A real display, which can be split into several outputs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    pub name: String,
    pub rect: Rect,
    /// From its corner; none: it is one output.
    pub areas: Vec<Rect>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The primary one first.
    pub outputs: Vec<Output>,
    pub displays: Vec<Display>,
    /// How many times an app has taken the clipboard.
    pub copies: u32,
    /// Bottom to top, those of all desktops.
    pub windows: Vec<Window>,
    #[serde(default)]
    pub panels: Vec<Panel>,
    pub active: Option<u64>,
    pub desktop: u32,
    pub desktops: Vec<String>,
    pub showing_desktop: bool,
    /// What is under the shell's panels is blurred.
    #[serde(default)]
    pub glass: bool,
    /// The keyboard layouts ("us", "ru") and the one in use.
    pub layouts: Vec<String>,
    pub layout: u32,
    /// There is one, and its swipes are told ([`Event::Swipe`]).
    #[serde(default)]
    pub touchpad: bool,
}

impl State {
    pub fn window(&self, id: u64) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub x: i32,
    pub y: i32,
    /// Buttons held, as X has them in a state mask (0x100 the first).
    pub buttons: u16,
    /// An app holds it: locked or confined (games).
    pub held: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// To the front, with the focus, back from minimized and to its desktop.
    Activate,
    Raise,
    Show,
    Minimize,
    Close,
    /// Maximized, or back.
    Zoom,
    /// Ends its program.
    Kill,
    /// The visible frame.
    Configure {
        x: Option<i32>,
        y: Option<i32>,
        w: Option<i32>,
        h: Option<i32>,
    },
    ToDesktop(u32),
}

/// What is done to a surface of the asking client's own: a panel, a menu,
/// a window an X client's is shown in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceOp {
    /// Exactly there. A size of 0 leaves the size to the client.
    Place(Rect),
    /// Where it takes the pointer, in its own coordinates; none: all of it.
    Shape(Option<Vec<Rect>>),
    /// Under the docks, not over them.
    UnderDocks(bool),
    /// It has the keyboard, whatever is active: an X client grabbed it for
    /// its frameless window.
    Focus(bool),
    /// Live glass under it, of the shell's panels, from its next frame on.
    /// Menus and banners have it all over without asking.
    Glass(Option<Glass>),
}

/// A pane of glass, in its surface's coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Glass {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub opacity: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Combo {
    #[serde(default)]
    pub sup: bool,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub alt: bool,
    #[serde(default)]
    pub shift: bool,
    /// The keysym it has unshifted on a Latin layout.
    pub sym: u32,
}

/// Title bars, as the home desktop has them. Colours are 0xRRGGBB, of the
/// active window, then of the others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Look {
    pub title: [u32; 2],
    pub text: [u32; 2],
    /// Family and size in points.
    pub font: Option<(String, f32)>,
    /// The buttons left and right of the title: I, M and C for minimize,
    /// maximize and close.
    pub left: String,
    pub right: String,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            title: [0xebebed, 0xfafafb],
            text: [0x333338, 0x929295],
            font: None,
            left: String::new(),
            right: "IMC".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    State,
    Watch,
    Pointer,
    WarpPointer {
        x: i32,
        y: i32,
    },
    Window {
        id: u64,
        action: Action,
    },
    Surface {
        surface: u32,
        op: SurfaceOp,
    },
    /// Pixels (BGRX rows) of a window's visible frame, of a [`Panel`], or
    /// of the screen. Of a whole window, the fourth byte is its outline: 0
    /// outside its round corners.
    Capture {
        window: Option<u64>,
        rect: Rect,
    },
    /// The clipboard's text.
    Clipboard,
    SetClipboard(String),
    SwitchDesktop(u32),
    SetDesktops(u32),
    ShowDesktop(bool),
    NextLayout,
    /// The combinations taken from apps, in place of those before.
    Bind(Vec<Combo>),
    /// Types these for the user, who holds other keys now.
    Type(Vec<Combo>),
    SetLook(Look),
    /// Makes the areas of a display (from its corner) outputs of their own;
    /// none, or one: it is whole again.
    Split {
        display: String,
        areas: Vec<Rect>,
    },
    /// Ends the session.
    Quit,
    /// Input as if from devices; only in a headless compositor (tests).
    Inject(Inject),
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Inject {
    Move {
        x: f64,
        y: f64,
    },
    /// Linux' button code (0x110 the left one).
    Button {
        button: u32,
        down: bool,
    },
    /// Linux' key code.
    Key {
        code: u32,
        down: bool,
    },
    Swipe(Swipe),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Ok,
    State(State),
    Pointer(Pointer),
    Text(Option<String>),
    /// So many bytes follow.
    Pixels(usize),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// What is now, in full: sent first, and whenever it changed.
    State(State),
    /// A bound combination; `repeated`: held down.
    Combo { combo: Combo, repeated: bool },
    /// Super was tapped alone.
    Launcher,
    /// An app looks at the screen or at another's window.
    Activity(paw_core::activity::Report),
    /// A button went down over what is not of the client with this pid.
    Pressed { over: Option<i32> },
    /// Several fingers on the touchpad, wherever the pointer is.
    Swipe(Swipe),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_one_line_each() {
        let all = [
            Request::State,
            Request::Window {
                id: 3,
                action: Action::Configure {
                    x: Some(1),
                    y: None,
                    w: None,
                    h: None,
                },
            },
            Request::Surface {
                surface: 7,
                op: SurfaceOp::Shape(Some(vec![Rect::new(0, 0, 1, 1)])),
            },
        ];
        for request in all {
            let line = serde_json::to_string(&request).unwrap();
            assert!(!line.contains('\n'));
            assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), request);
        }
    }
}
