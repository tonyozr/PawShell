//! Discover PawShell: what the shell can do that is easy to miss, one
//! card at a time. Flipped through with the arrows, the arrow keys or a
//! sideways swipe; typing searches every card (titles, text and the words
//! people may look for them by, also typed in the wrong keyboard layout).
//! Some cards have a button that shows the thing itself.
//!
//! An ordinary window, like Settings: the system's title bar, listed in
//! the dock, one at a time. Opened again, it goes on from the card after
//! the one last seen.

use std::cell::{Cell, RefCell};

use gpui::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Entity, FocusHandle, FontWeight,
    Hsla, InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Render, ScrollEvent,
    StatefulInteractiveElement, Styled, TitlebarOptions, Window, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions, div, hsla, point,
    prelude::FluentBuilder, px, size, svg,
};

use crate::platform;
use crate::settings::{Palette, palette};
use crate::state::ShellState;
use crate::theme::ui_font;

const WIDTH: f32 = 540.;
const HEIGHT: f32 = 420.;
const TITLE: &str = "Discover PawShell";
/// A sideways swipe this long flips a card.
const SWIPE: f32 = 80.;

thread_local! {
    static OPEN: RefCell<Option<WindowHandle<DiscoverView>>> = const { RefCell::new(None) };
    /// The card shown last, so the next opening shows something new.
    static LAST: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Opens the window, or brings it to the front if it is open.
pub fn show(state: Entity<ShellState>, cx: &mut App) {
    show_searching(String::new(), state, cx);
}

/// Opens it with a search typed in (for development).
pub fn show_searching(query: String, state: Entity<ShellState>, cx: &mut App) {
    if let Some(handle) = OPEN.with(|o| *o.borrow())
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    let Some(display) = crate::screens::here(cx) else {
        return;
    };
    let screen = display.bounds();
    let panel = size(px(WIDTH), px(HEIGHT).min(screen.size.height - px(120.)));
    let origin = point(
        screen.origin.x + (screen.size.width - panel.width) / 2.,
        screen.origin.y + (screen.size.height - panel.height) * 0.4,
    );
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin,
                size: panel,
            })),
            titlebar: Some(TitlebarOptions {
                title: Some(TITLE.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_resizable: false,
            is_minimizable: true,
            display_id: Some(display.id()),
            window_background: WindowBackgroundAppearance::Opaque,
            window_decorations: Some(WindowDecorations::Server),
            app_id: Some("pawshell-discover".into()),
            ..Default::default()
        },
        move |window, cx| {
            platform::set_window_icon(
                platform::native_handle(window),
                window.scale_factor(),
                paw_ui::discover_icon,
            );
            platform::mark_app_window(platform::native_handle(window));
            window.activate_window();
            cx.new(|cx| {
                let mut view = DiscoverView::new(state, window, cx);
                view.query = query;
                view
            })
        },
    );
    cx.spawn(async move |_| match handle.await {
        Ok(handle) => OPEN.with(|o| *o.borrow_mut() = Some(handle)),
        Err(err) => log::error!("Discover window: {err:#}"),
    })
    .detach();
}

/// What a card's button does.
#[derive(Clone, Copy)]
enum Action {
    Apps,
    /// PawShell Settings at a section.
    Settings(&'static str),
    ConfigFile,
    TaskManager,
}

/// One thing worth knowing.
struct Card {
    /// Where in the shell it is ("Dock").
    area: &'static str,
    title: &'static str,
    text: String,
    /// More words it may be searched by.
    keywords: &'static str,
    icon: &'static str,
    /// Hue of the icon's tile (degrees).
    hue: f32,
    action: Option<(&'static str, Action)>,
}

impl Card {
    fn new(area: &'static str, title: &'static str, text: impl Into<String>) -> Card {
        let (icon, hue) = match area {
            "Menu Bar" => ("menubar", 211.),
            "Menus" => ("search", 265.),
            "Dock" => ("dock", 250.),
            "Apps" => ("sparkle", 330.),
            "Desktop" => ("picture", 190.),
            "Windows" => ("windows", 205.),
            "Keyboard" => ("keyboard", 330.),
            "Look" => ("sparkle", 38.),
            "Settings" => ("sparkle", 150.),
            "Sign-in" => ("person", 140.),
            "X11" => ("x11", 25.),
            _ => ("sparkle", 0.),
        };
        Card {
            area,
            title,
            text: text.into(),
            keywords: "",
            icon,
            hue,
            action: None,
        }
    }

    fn keywords(mut self, keywords: &'static str) -> Card {
        self.keywords = keywords;
        self
    }

    fn icon(mut self, icon: &'static str) -> Card {
        self.icon = icon;
        self
    }

    fn action(mut self, label: &'static str, action: Action) -> Card {
        self.action = Some((label, action));
        self
    }

    fn color(&self) -> Hsla {
        hsla(self.hue / 360., 0.75, 0.52, 1.)
    }

    /// How well it matches every word of the query: 0 in the title, 1 in
    /// its area or keywords, 2 in the text; `None`: some word is missing.
    fn rank(&self, words: &[&str]) -> Option<u8> {
        let title = self.title.to_lowercase();
        let tags = format!("{} {}", self.area, self.keywords).to_lowercase();
        let text = self.text.to_lowercase();
        words
            .iter()
            .map(|word| {
                if title.contains(word) {
                    Some(0)
                } else if tags.contains(word) {
                    Some(1)
                } else if text.contains(word) {
                    Some(2)
                } else {
                    None
                }
            })
            .try_fold(0, |worst, rank| Some(rank?.max(worst)))
    }
}

/// The cards, those of this platform only.
fn cards() -> Vec<Card> {
    let windows = cfg!(windows);
    let super_key = if windows { "Win" } else { "Super" };
    let mut cards = vec![
        Card::new(
            "Menu Bar",
            "A menu bar that takes no room",
            "The menu bar is painted on the desktop itself, under every window. It \
             reserves no space, so a maximized window gets the whole screen, and \
             clicking it never takes the keyboard away from the app you are in.",
        )
        .keywords("focus space fullscreen maximize immaterial"),
        Card::new(
            "Menus",
            "Search the menus",
            "Open the app's menu (its name, next to the paw) or Help and just start \
             typing. Commands are found in all of the app's menus, PawShell's own \
             included; Enter runs the one picked.",
        )
        .keywords("find command help type filter"),
        Card::new(
            "Menus",
            "Hold Alt for more",
            "With a menu open, hold Alt and some items change: in the paw menu, \
             PawShell Settings… becomes Edit config.toml…; in a dock icon's menu, \
             Quit becomes Force Quit.",
        )
        .keywords("option modifier alternate hidden secret force quit")
        .icon("sparkle"),
        Card::new(
            "Apps",
            "Wrong layout? Still found",
            "The Apps window does not mind the keyboard layout: “ntrcn” finds \
             “Текст” and “сркщьу” finds Chrome. First letters work too: “vsc” \
             finds Visual Studio Code.",
        )
        .keywords("launcher search russian cyrillic qwerty abbreviation start program")
        .icon("keyboard")
        .action("Open Apps", Action::Apps),
        Card::new(
            "Dock",
            "Keep apps by dragging them",
            "Drag an app from the Apps window onto the dock to keep it there. Drag \
             icons along the dock to reorder them, and out of it to remove them.",
        )
        .keywords("pin keep remove reorder drag favorite"),
        Card::new(
            "Dock",
            "Hide what you never open",
            "Right-click an app in the Apps window to hide it, or everything in its \
             menu folder with it. The number of hidden apps at the top brings them back.",
        )
        .keywords("apps launcher hide unhide folder clean"),
        Card::new(
            "Dock",
            "See what an app's icon stands for",
            "Right-click an app in the Apps window and hold Alt: Properties tells what \
             file or shortcut it is and where it leads.",
        )
        .keywords("apps launcher alt properties shortcut target folder"),
        Card::new(
            "Dock",
            "Find files with the apps",
            "Type in the Apps window to find files by name too. Tab goes through the \
             categories.",
        )
        .keywords("apps launcher search file category filter"),
        Card::new(
            "Dock",
            "A middle click for another window",
            "Middle-click an app kept in the dock to start one more of it. A plain \
             click brings the app forward; clicking again goes through its windows.",
        )
        .keywords("middle click new instance window cycle mouse wheel"),
        Card::new(
            "Dock",
            "Drop files on the dock",
            "Drop files on an app's icon to open them with it, on a folder to move \
             them into it, or on the Trash to throw them away.",
        )
        .keywords("drag drop open with move trash delete files"),
        Card::new(
            "Dock",
            "Folders in the dock",
            "Right-click an icon in the dock and choose Add a Folder to the Dock… \
             (Downloads, say). A click on the folder lists what is in it.",
        )
        .keywords("stack downloads documents folder directory"),
        Card::new(
            "Dock",
            "Choose what starts at sign-in",
            "A dock icon's menu has Options ▸ Open at Login. Never Open at Login \
             keeps an app from starting by itself, whatever its own settings say.",
        )
        .keywords("startup autostart login boot autorun"),
        Card::new(
            "Dock",
            "When an app stops answering",
            "An app that hangs says Application Not Responding in its dock menu, \
             with Force Quit right there. Task Manager… in the paw menu \
             (Ctrl+Shift+Esc) shows everything that runs.",
        )
        .keywords("hang hung frozen freeze kill force quit task manager process")
        .action("Task Manager", Action::TaskManager),
        Card::new(
            "Dock",
            "Icons that grow",
            "Magnification makes dock icons swell under the pointer, as on a Mac. \
             It is off by default: turn it on in PawShell Settings ▸ Dock, along \
             with the icons' size.",
        )
        .keywords("magnify zoom size bigger macos")
        .action("Dock Settings", Action::Settings("dock")),
        Card::new(
            "Menu Bar",
            "Volume with the scroll wheel",
            "Scroll over the volume icon to turn the sound up or down without \
             opening anything. A click shows a slider and the output devices to \
             choose from.",
        )
        .keywords("sound audio speaker headphones output device scroll wheel mute")
        .icon("volume-2"),
        Card::new(
            "Menu Bar",
            "The keyboard layout",
            if windows {
                "With more than one layout, the menu bar shows the one in use. Click \
                 it to switch; right-click it for the on-screen keyboard."
            } else {
                "With more than one layout, the menu bar shows the one in use. Click \
                 it to switch, or press Super+Space; right-click it for the \
                 on-screen keyboard. The layouts come from KDE Plasma's or GNOME's \
                 settings."
            },
        )
        .keywords("language input switch russian english on-screen virtual keyboard")
        .icon("keyboard"),
        Card::new(
            "Menu Bar",
            "Arrange the menu bar",
            "Drag the menu bar's icons to put them in another order. Drop one on \
             the Control Center icon to keep it there as a tile; drag a tile out of \
             Control Center to bring it back.",
        )
        .keywords("status tray icons reorder tile control center")
        .icon("control-center"),
        Card::new(
            "Menu Bar",
            "Control Center",
            "The toggles icon in the menu bar opens Control Center: network and \
             Bluetooth, sound, what is playing, Do Not Disturb and the keyboard \
             layout, all in one place.",
        )
        .keywords("wifi bluetooth network media music playing now do not disturb")
        .icon("control-center"),
        Card::new(
            "Menu Bar",
            "An app out of startup, through the Trash",
            "Drag an app's icon from the right of the menu bar onto the dock's \
             Trash, or just out of the menu bar with Super (the Windows key) held: \
             the app quits and no longer starts when you sign in. Tray in Settings \
             lists such apps, and lets them start again.",
        )
        .keywords("tray autostart remove startup trash quit super windows key block allow")
        .action("Tray Settings", Action::Settings("tray")),
        Card::new(
            "Menu Bar",
            "Notifications under the clock",
            "Click the clock for the notifications you may have missed. A banner \
             stays while the pointer is on it, and a click opens what it is about. \
             Do Not Disturb is in Control Center.",
        )
        .keywords("notification center banners do not disturb clock quiet")
        .icon("moon"),
        Card::new(
            "Desktop",
            "The desktop has a menu too",
            "Right-click the desktop for the menu bar's menus, Desktop last: Show \
             All Windows, Hide All Windows and Change Desktop Background….",
        )
        .keywords("right click context menu wallpaper hide show windows"),
        Card::new(
            "Desktop",
            "A wallpaper of your own",
            "PawShell Settings ▸ Desktop takes any picture as the wallpaper, and \
             lays it out to fill, fit, stretch, center or tile. macOS' dynamic \
             wallpapers (HEIC) change with light and dark or the time of day.",
        )
        .keywords("wallpaper background picture image photo heic dynamic")
        .action("Desktop Settings", Action::Settings("desktop")),
        Card::new(
            "Look",
            "Glass, by PawShell",
            "The dock, menus and panels are frosted glass: PawShell blurs the \
             wallpaper under them itself, so it works on any system. The menu \
             bar's text turns dark or light to stay readable on your wallpaper.",
        )
        .keywords("blur transparent frosted theme dark light appearance"),
        Card::new(
            "Windows",
            "Minimize and zoom from the keyboard",
            format!(
                "{super_key}+Down minimizes the window in front and {super_key}+Up \
                 zooms it. Apps without a Window menu get one, with all their \
                 windows and Bring All to Front."
            ),
        )
        .keywords("maximize minimize shortcut hotkey keyboard window menu"),
        Card::new(
            "Keyboard",
            "Super is the main key",
            "Super (❖) copies with C, closes with W, quits with Q and hides with H; \
             ❖Tab goes between windows. In terminals ❖C copies, and Ctrl+C still \
             interrupts. Every one can be changed.",
        )
        .keywords("shortcut hotkey keyboard super win key copy paste quit switch")
        .icon("keyboard")
        .action("Keyboard Settings", Action::Settings("keyboard")),
        Card::new(
            "Windows",
            "Hide Others",
            "The app's menu has Hide Others: one click leaves only the app you are \
             working in. Show All brings the rest back.",
        )
        .keywords("focus declutter hide show all windows"),
        Card::new(
            "Settings",
            "Every setting, as text",
            "All PawShell's settings live in config.toml. Edit it and choose Reload \
             Settings in the paw menu: no restart needed. A file with a mistake is \
             never written over; PawShell Settings says what is wrong.",
        )
        .keywords("config toml file edit reload configure preferences")
        .action("Edit config.toml", Action::ConfigFile),
        Card::new(
            "Settings",
            "Restart only the shell",
            "Restart PawShell in the paw menu starts the menu bar, dock and desktop \
             again in a moment; your apps and their windows stay as they are.",
        )
        .keywords("reload restart crash stuck"),
    ];
    if windows {
        cards.extend([
            Card::new(
                "Apps",
                "The Windows key opens Apps",
                "With PawShell as the shell, tap the Windows key for the Apps \
                 window: type, then Enter.",
            )
            .keywords("start menu launcher win key")
            .icon("windows")
            .action("Open Apps", Action::Apps),
            Card::new(
                "Sign-in",
                "PawShell or Explorer, at sign-in",
                "The session chooser starts PawShell or Explorer after you sign in, \
                 and can remember the last choice. Set to start at once, it still \
                 shows while Shift is held.",
            )
            .keywords("session explorer shell login shift chooser")
            .action("Sign-in Settings", Action::Settings("sign-in")),
            Card::new(
                "Windows",
                "Store apps without Explorer",
                "PawShell hosts Windows' immersive shell, so Settings, Calculator \
                 and other Store apps start even with Explorer gone.",
            )
            .keywords("uwp store immersive explorer calculator settings"),
            Card::new(
                "X11",
                "X11 apps as Windows windows",
                "PawShell has an X server of its own: X11 apps started from \
                 PawShell open as ordinary windows of Windows. It is \
                 experimental; turn it on in PawShell Settings ▸ X11.",
            )
            .keywords("xserver linux gui wsl display")
            .action("X11 Settings", Action::Settings("x11")),
        ]);
    } else {
        cards.push(
            Card::new(
                "Desktop",
                "At home in KDE or GNOME",
                "PawShell follows the desktop you use: the background, font, icons, \
                 display arrangement and keyboard layouts come from KDE Plasma's \
                 or GNOME's settings, and so do the apps' looks. PawShell Settings \
                 ▸ Desktop says which.",
            )
            .keywords("kde plasma gnome theme home desktop xsettings dark")
            .action("Desktop Settings", Action::Settings("desktop")),
        );
    }
    cards
}

pub struct DiscoverView {
    state: Entity<ShellState>,
    focus: FocusHandle,
    cards: Vec<Card>,
    /// The card shown.
    at: usize,
    query: String,
    /// The result picked with the arrow keys.
    selected: usize,
    /// Sideways scrolling not yet turned into a flip.
    swipe: f32,
}

impl DiscoverView {
    fn new(state: Entity<ShellState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let cards = cards();
        let at = LAST.get().map_or(0, |last| (last + 1) % cards.len());
        LAST.set(Some(at));
        DiscoverView {
            state,
            focus,
            cards,
            at,
            query: String::new(),
            selected: 0,
            swipe: 0.,
        }
    }

    /// Cards matching the query, best first (indices).
    fn results(&self) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        let alternate = crate::apps::switch_layout(&query);
        let ranked = |query: &str| -> Vec<(u8, usize)> {
            let words: Vec<&str> = query.split_whitespace().collect();
            self.cards
                .iter()
                .enumerate()
                .filter_map(|(i, card)| Some((card.rank(&words)?, i)))
                .collect()
        };
        let mut found = ranked(&query);
        // Typed in the other layout: those results too, after these.
        if let Some(alternate) = alternate {
            for (rank, i) in ranked(&alternate) {
                if !found.iter().any(|(_, j)| *j == i) {
                    found.push((rank + 3, i));
                }
            }
        }
        found.sort();
        found.into_iter().map(|(_, i)| i).collect()
    }

    fn go(&mut self, at: usize, cx: &mut Context<Self>) {
        self.at = at % self.cards.len();
        LAST.set(Some(self.at));
        cx.notify();
    }

    fn flip(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = self.cards.len();
        self.go(
            if forward {
                self.at + 1
            } else {
                self.at + n - 1
            },
            cx,
        );
    }

    /// Shows a card found by search.
    fn open_card(&mut self, at: usize, cx: &mut Context<Self>) {
        self.query.clear();
        self.selected = 0;
        self.go(at, cx);
    }

    fn run(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::Apps => crate::apps::toggle(cx),
            Action::Settings(section) => crate::settings::show_at(section, self.state.clone(), cx),
            Action::ConfigFile => crate::desktop::open_config_file(),
            Action::TaskManager => platform::open_task_manager(),
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.query.trim().is_empty() {
            return;
        }
        let delta = event.delta.pixel_delta(px(40.));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        // Sideways, or a wheel turned down for the next card.
        let d = if dx.abs() > dy.abs() { -dx } else { -dy };
        if d.signum() != self.swipe.signum() {
            self.swipe = 0.;
        }
        self.swipe += d;
        if self.swipe.abs() >= SWIPE {
            let forward = self.swipe > 0.;
            self.swipe = 0.;
            self.flip(forward, cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let searching = !self.query.trim().is_empty();
        match keystroke.key.as_str() {
            "escape" if self.query.is_empty() => window.remove_window(),
            "escape" => {
                self.query.clear();
                self.selected = 0;
            }
            "backspace" => {
                if modifiers.control {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.selected = 0;
            }
            "enter" if searching => {
                if let Some(&at) = self.results().get(self.selected) {
                    self.open_card(at, cx);
                }
                return;
            }
            "up" if searching => self.selected = self.selected.saturating_sub(1),
            "down" if searching => {
                self.selected = (self.selected + 1).min(self.results().len().saturating_sub(1))
            }
            "left" if !searching => return self.flip(false, cx),
            "right" if !searching => return self.flip(true, cx),
            "home" if !searching => return self.go(0, cx),
            "end" if !searching => return self.go(self.cards.len() - 1, cx),
            _ => {
                let typed = keystroke
                    .key_char
                    .as_ref()
                    .filter(|_| !modifiers.control && !modifiers.alt && !modifiers.platform);
                match typed {
                    // A space first does not start a search.
                    Some(text) if text == " " && self.query.is_empty() => return,
                    Some(text) if !text.chars().any(char::is_control) => {
                        self.query.push_str(text);
                        self.selected = 0;
                    }
                    _ => return,
                }
            }
        }
        cx.notify();
    }
}

/// The coloured tile with a card's icon.
fn tile(card: &Card, side: f32) -> AnyElement {
    div()
        .size(px(side))
        .flex_none()
        .rounded(px(side * 0.24))
        .bg(card.color())
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(paw_ui::status_icon(card.icon))
                .size(px(side * 0.62))
                .text_color(gpui::white()),
        )
        .into_any_element()
}

impl DiscoverView {
    fn search_field(&self, p: &Palette) -> AnyElement {
        let empty = self.query.is_empty();
        let caret = || div().w(px(1.5)).h(px(16.)).bg(p.accent);
        div()
            .mx(px(16.))
            .mt(px(14.))
            .h(px(32.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(8.))
            .bg(p.well)
            .child(
                svg()
                    .path(paw_ui::status_icon("search"))
                    .size(px(14.))
                    .text_color(p.dim),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .text_size(px(13.))
                    .when(empty, |d| {
                        d.child(caret()).child(
                            div()
                                .ml(px(2.))
                                .text_color(p.dim)
                                .child("Search what PawShell can do: dock, volume, startup…"),
                        )
                    })
                    .when(!empty, |d| d.child(self.query.clone()).child(caret())),
            )
            .into_any_element()
    }

    fn card(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let card = &self.cards[self.at];
        let n = self.cards.len();
        let arrow = |id: &'static str, sign: &'static str, forward: bool| {
            div()
                .id(id)
                .size(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(p.well)
                .text_size(px(15.))
                .cursor_pointer()
                .hover(|s| s.bg(p.chosen))
                .child(sign)
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.flip(forward, cx)))
        };
        // A dot per card; the one shown long.
        let dots = (0..n).map(|i| {
            let here = i == self.at;
            div()
                .id(("dot", i))
                .h(px(6.))
                .w(px(if here { 16. } else { 6. }))
                .rounded_full()
                .bg(if here { p.accent } else { p.well })
                .cursor_pointer()
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.go(i, cx)))
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("card")
                    .flex_1()
                    .min_h_0()
                    .m(px(16.))
                    .p(px(24.))
                    .rounded(px(14.))
                    .bg(p.group)
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .child(tile(card, 44.))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.dim)
                                            .child(card.area.to_uppercase()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(19.))
                                            .font_weight(FontWeight::BOLD)
                                            .child(card.title),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .child(card.text.clone()),
                    )
                    .children(card.action.map(|(label, action)| {
                        div().flex().pt(px(6.)).child(
                            div()
                                .id("action")
                                .px(px(14.))
                                .h(px(28.))
                                .flex()
                                .items_center()
                                .rounded(px(7.))
                                .bg(p.accent)
                                .text_color(gpui::white())
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .child(label)
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    view.run(action, cx)
                                })),
                        )
                    })),
            )
            .child(
                div()
                    .px(px(16.))
                    .pb(px(14.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(arrow("back", "‹", false))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .justify_center()
                                    .gap(px(4.))
                                    .children(dots),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.dim)
                                    .child(format!("{} of {n}", self.at + 1)),
                            ),
                    )
                    .child(arrow("next", "›", true)),
            )
            .into_any_element()
    }

    fn results_list(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let results = self.results();
        if results.is_empty() {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .child(div().text_size(px(15.)).child("Nothing found"))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.dim)
                        .child("Try another word: menu, files, keyboard, sound…"),
                )
                .into_any_element();
        }
        let selected = self.selected.min(results.len() - 1);
        div()
            .id("results")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(results.into_iter().enumerate().map(|(n, at)| {
                let card = &self.cards[at];
                let first = card.text.split(". ").next().unwrap_or_default().to_string();
                div()
                    .id(("result", at))
                    .px(px(8.))
                    .py(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(n == selected, |d| d.bg(p.chosen))
                    .hover(|s| s.bg(p.hover))
                    .child(tile(card, 28.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.))
                                    .items_baseline()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(card.title),
                                    )
                                    .child(
                                        div().text_size(px(11.)).text_color(p.dim).child(card.area),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.dim)
                                    .truncate()
                                    .child(first),
                            ),
                    )
                    .on_click(
                        cx.listener(move |view, _: &ClickEvent, _, cx| view.open_card(at, cx)),
                    )
            }))
            .into_any_element()
    }
}

impl Render for DiscoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(crate::theme::appearance(window));
        let body = if self.query.trim().is_empty() {
            self.card(&p, cx)
        } else {
            self.results_list(&p, cx)
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_scroll(cx.listener(Self::scroll))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(ui_font())
            .text_color(p.text)
            .bg(p.background)
            .child(self.search_field(&p))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_finds_by_every_word() {
        let cards = cards();
        let words = |q: &'static str| -> Vec<&'static str> { q.split_whitespace().collect() };
        let titles: Vec<_> = cards
            .iter()
            .filter(|c| c.rank(&words("volume scroll")).is_some())
            .map(|c| c.title)
            .collect();
        assert_eq!(titles, ["Volume with the scroll wheel"]);
        assert!(cards.iter().all(|c| c.rank(&words("qqqzzz")).is_none()));
    }

    #[test]
    fn cards_are_complete() {
        for card in cards() {
            assert!(!card.title.is_empty() && !card.text.is_empty());
            assert!(
                card.text.len() < 400,
                "{} is too long for a card",
                card.title
            );
        }
    }
}
