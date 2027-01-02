//! The X side: windows, drawing, and what the desktop tells and is asked.
//! Shapes and text are requests of the core protocol: PawShell's server
//! draws them on the GPU, antialiased.

use std::cell::RefCell;
use std::collections::HashMap;

use anyhow::{Context as _, Result};
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::render::{self, ConnectionExt as _, PictOp, Pictformat, Transform};
use x11rb::protocol::xinput::ConnectionExt as _;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::corners::{Action, Area};

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        UTF8_STRING, WM_PROTOCOLS, WM_DELETE_WINDOW,
        _NET_SUPPORTED, _NET_CLIENT_LIST, _NET_CLIENT_LIST_STACKING, _NET_ACTIVE_WINDOW,
        _NET_NUMBER_OF_DESKTOPS, _NET_CURRENT_DESKTOP, _NET_DESKTOP_NAMES, _NET_SHOWING_DESKTOP,
        _NET_DESKTOP_VIEWPORT, _PAW_SHOWN_DESKTOPS,
        _NET_WM_NAME, _NET_WM_PID, _NET_WM_DESKTOP, _NET_WM_ACTION_CHANGE_DESKTOP,
        _NET_WM_STATE, _NET_WM_STATE_HIDDEN, _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_WINDOW_TYPE, _NET_WM_WINDOW_TYPE_NORMAL, _NET_WM_WINDOW_TYPE_DIALOG,
        _NET_WM_WINDOW_TYPE_DOCK, _NET_WM_WINDOW_TYPE_DESKTOP, _NET_WM_STATE_BELOW, _NET_WM_ICON,
        _NET_SYSTEM_TRAY_OPCODE, _XEMBED_INFO, _XSETTINGS_SETTINGS,
        _PAW_ACTIONS, _PAW_ACTION, _PAW_REMOVE_DESKTOP, _PAW_ADD_DESKTOP,
        _PAW_CLIENT_LIST_ELSEWHERE, _PAW_DESKTOP_WINDOWS, _PAW_DOCK_WINDOWS,
        _PAW_ACTION_APPS, _PAW_ACTION_NOTIFICATIONS, _PAW_ACTION_LOCK,
        _PAW_ACTION_TOUCHPAD, _PAW_TOUCHPAD_SWIPES,
    }
}

/// Colours are 0xAARRGGBB, not premultiplied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub back: u32,
    pub panel: u32,
    pub line: u32,
    pub text: u32,
    pub dim: u32,
    pub accent: u32,
}

impl Theme {
    fn of(dark: bool, accent: u32) -> Theme {
        let accent = 0xff00_0000 | accent;
        if dark {
            Theme {
                back: 0xff24_2528,
                panel: 0xff33_353a,
                line: 0xff4a_4d54,
                text: 0xfff2_f3f5,
                dim: 0xff9a_9ea8,
                accent,
            }
        } else {
            Theme {
                back: 0xfff4_f4f6,
                panel: 0xffff_ffff,
                line: 0xffd0_d2d8,
                text: 0xff1c_1d21,
                dim: 0xff6d_717a,
                accent,
            }
        }
    }
}

/// The colour of text on `color`.
pub fn text_on(color: u32) -> u32 {
    let part = |shift: u32| (color >> shift & 0xff) as f32;
    let light = 0.299 * part(16) + 0.587 * part(8) + 0.114 * part(0);
    if light > 165. {
        0xff1c_1d21
    } else {
        0xffff_ffff
    }
}

pub struct X {
    pub c: RustConnection,
    pub a: Atoms,
    pub root: Window,
    screen: usize,
    /// PawShell's own server: it blends 32-bit windows, and keeps what
    /// covered windows show.
    pub paw: bool,
    argb: Option<(Visualid, Colormap)>,
    /// For drawables of 24 and 32 bits.
    gcs: [Gcontext; 2],
    fonts: RefCell<HashMap<(bool, u16), Font>>,
    /// RENDER's formats for those depths, where it is there.
    formats: Option<[Pictformat; 2]>,
    pub scale: f32,
    /// It has XInput 2.4, with swipes.
    pub gestures: bool,
}

/// The virtual desktops of a monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desks {
    pub names: Vec<String>,
    /// Their numbers among those of all monitors.
    pub numbers: Vec<usize>,
    /// The one shown, by its place here.
    pub current: usize,
    /// Other monitors have others. Else they are the same everywhere, and
    /// change together.
    pub own: bool,
}

impl Desks {
    /// The place here of a desktop of that number.
    pub fn find(&self, number: usize) -> Option<usize> {
        self.numbers.iter().position(|&n| n == number)
    }
}

/// What a window shows, kept by the server.
pub struct Shot {
    pixmap: Pixmap,
    picture: render::Picture,
    pub w: u16,
    pub h: u16,
    /// Made smaller, to be kept.
    pub small: bool,
}

/// Something drawn into.
#[derive(Clone, Copy)]
pub struct Surface<'a> {
    pub x: &'a X,
    pub id: Window,
    pub depth: u8,
}

pub fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle {
    Rectangle {
        x: x as i16,
        y: y as i16,
        width: w.max(0) as u16,
        height: h.max(0) as u16,
    }
}

impl X {
    pub fn open() -> Result<X> {
        let (c, screen) = x11rb::connect(None)?;
        let info = c.setup().roots[screen].clone();
        let root = info.root;
        let a = Atoms::new(&c)?.reply()?;
        let paw = c.setup().vendor == b"PawShell";
        let compositor = {
            let name = format!("_NET_WM_CM_S{screen}");
            let atom = c.intern_atom(false, name.as_bytes())?.reply()?.atom;
            c.get_selection_owner(atom)?.reply()?.owner != 0
        };
        let visual = (info.allowed_depths.iter())
            .filter(|d| d.depth == 32)
            .flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xff_0000)
            .filter(|_| paw || compositor);
        let argb = match visual {
            Some(visual) => {
                let map = c.generate_id()?;
                c.create_colormap(ColormapAlloc::NONE, map, root, visual.visual_id)?;
                Some((visual.visual_id, map))
            }
            None => None,
        };
        let mut gcs = [0; 2];
        for (gc, depth) in gcs.iter_mut().zip([info.root_depth, 32]) {
            // A GC is for drawables of one depth.
            let sample = c.generate_id()?;
            c.create_pixmap(depth, sample, root, 1, 1)?;
            *gc = c.generate_id()?;
            let values = CreateGCAux::new()
                .graphics_exposures(0)
                .subwindow_mode(SubwindowMode::INCLUDE_INFERIORS);
            c.create_gc(*gc, sample, &values)?;
            c.free_pixmap(sample)?;
        }
        let formats = formats(&c);
        let gestures = tells_gestures(&c).unwrap_or(false);
        let mut x = X {
            c,
            a,
            root,
            screen,
            paw,
            argb,
            gcs,
            fonts: RefCell::default(),
            formats,
            scale: 1.,
            gestures,
        };
        let dpi = x.look().dpi.unwrap_or(96);
        x.scale = (dpi as f32 / 96.).clamp(1., 4.);
        Ok(x)
    }

    /// A length in this display's pixels.
    pub fn px(&self, length: i32) -> i32 {
        (length as f32 * self.scale).round() as i32
    }

    pub fn screen_atom(&self, name: &str) -> Result<Atom> {
        let name = format!("{name}{}", self.screen);
        Ok(self.c.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }

    pub fn owner(&self, selection: Atom) -> Result<Window> {
        Ok(self.c.get_selection_owner(selection)?.reply()?.owner)
    }

    fn look(&self) -> paw_x11::xsettings::Look {
        let blob = || -> Result<Vec<u8>> {
            let owner = self.owner(self.screen_atom("_XSETTINGS_S")?)?;
            anyhow::ensure!(owner != 0);
            let name = self.a._XSETTINGS_SETTINGS;
            let read = self
                .c
                .get_property(false, owner, name, AtomEnum::ANY, 0, 1 << 16)?;
            Ok(read.reply()?.value)
        };
        blob().map_or_else(|_| Default::default(), |b| paw_x11::xsettings::decode(&b))
    }

    pub fn theme(&self) -> Theme {
        let look = self.look().appearance;
        Theme::of(look.dark == Some(true), look.accent)
    }

    pub fn words(&self, window: Window, property: Atom) -> Vec<u32> {
        let read = || -> Result<Vec<u32>> {
            let r = self
                .c
                .get_property(false, window, property, AtomEnum::ANY, 0, 1 << 16)?
                .reply()?;
            Ok(r.value32().map(Iterator::collect).unwrap_or_default())
        };
        read().unwrap_or_default()
    }

    pub fn first(&self, window: Window, property: Atom) -> Option<u32> {
        self.words(window, property).first().copied()
    }

    /// A text property, where there is one.
    pub fn property(&self, window: Window, property: Atom) -> Option<String> {
        let all = (self.c).get_property(false, window, property, AtomEnum::ANY, 0, 1024);
        let all = all.ok()?.reply().ok()?;
        (all.format == 8).then(|| String::from_utf8_lossy(&all.value).into_owned())
    }

    pub fn text(&self, window: Window, property: Atom) -> String {
        self.property(window, property).unwrap_or_default()
    }

    /// The monitors; the whole screen where RandR does not tell.
    pub fn monitors(&self) -> Result<Vec<Area>> {
        let told = || -> Result<Vec<Area>> {
            let present = self.c.query_extension(b"RANDR")?.reply()?.present;
            anyhow::ensure!(present);
            let all = self.c.randr_get_monitors(self.root, true)?.reply()?;
            let area = |m: &x11rb::protocol::randr::MonitorInfo| Area {
                x: m.x.into(),
                y: m.y.into(),
                w: m.width.into(),
                h: m.height.into(),
            };
            let mut found: Vec<Area> = Vec::new();
            for area in all.monitors.iter().map(area) {
                // Two may show the same.
                if !found.contains(&area) {
                    found.push(area);
                }
            }
            Ok(found)
        };
        if let Ok(all) = told()
            && !all.is_empty()
        {
            return Ok(all);
        }
        let g = self.c.get_geometry(self.root)?.reply()?;
        Ok(vec![Area {
            x: 0,
            y: 0,
            w: g.width.into(),
            h: g.height.into(),
        }])
    }

    /// The pointer, and the buttons held.
    pub fn pointer(&self) -> Result<((i32, i32), u16)> {
        let p = self.c.query_pointer(self.root)?.reply()?;
        Ok((
            (p.root_x.into(), p.root_y.into()),
            u16::from(p.mask) & 0x1f00,
        ))
    }

    /// Whether the desktop can do that.
    pub fn supports(&self, action: Action) -> bool {
        let a = &self.a;
        let supported = |atom| self.words(self.root, a._NET_SUPPORTED).contains(&atom);
        let hosted = |atom| self.words(self.root, a._PAW_ACTIONS).contains(&atom);
        match action {
            Action::None => true,
            Action::Overview | Action::AppWindows => supported(a._NET_CLIENT_LIST),
            Action::Desktop => supported(a._NET_SHOWING_DESKTOP),
            Action::PreviousDesktop | Action::NextDesktop => supported(a._NET_CURRENT_DESKTOP),
            Action::Apps => hosted(a._PAW_ACTION_APPS),
            Action::Notifications => hosted(a._PAW_ACTION_NOTIFICATIONS),
            Action::Lock => hosted(a._PAW_ACTION_LOCK),
        }
    }

    /// Whether the host opens the platform's settings of the touchpad.
    pub fn has_touchpad_settings(&self) -> bool {
        (self.words(self.root, self.a._PAW_ACTIONS)).contains(&self.a._PAW_ACTION_TOUCHPAD)
    }

    /// Whether desktops can be added, and whether any can be removed: by
    /// EWMH only the last.
    pub fn changes_desktops(&self) -> (bool, bool) {
        let supported = self.words(self.root, self.a._NET_SUPPORTED);
        (
            supported.contains(&self.a._NET_NUMBER_OF_DESKTOPS),
            supported.contains(&self.a._PAW_REMOVE_DESKTOP),
        )
    }

    /// Whether one can be added to a monitor that has its own.
    pub fn adds_to_monitors(&self) -> bool {
        (self.words(self.root, self.a._NET_SUPPORTED)).contains(&self.a._PAW_ADD_DESKTOP)
    }

    /// Whether windows can be moved to other desktops.
    pub fn moves_windows(&self) -> bool {
        (self.words(self.root, self.a._NET_SUPPORTED))
            .contains(&self.a._NET_WM_ACTION_CHANGE_DESKTOP)
    }

    /// Asks who manages the desktop, as pagers do.
    pub fn ask(&self, window: Window, message: Atom, data: [u32; 5]) -> Result<()> {
        let mask = EventMask::SUBSTRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_REDIRECT;
        let event = ClientMessageEvent::new(32, window, message, data);
        self.c.send_event(false, self.root, mask, event)?;
        self.c.flush()?;
        Ok(())
    }

    /// Brings a window forward, back from minimized if it is.
    pub fn activate(&self, window: Window) -> Result<()> {
        self.ask(window, self.a._NET_ACTIVE_WINDOW, [2, 0, 0, 0, 0])
    }

    /// Puts a window over the others of its desktop, on any desktop. Other
    /// window managers have their own order for that.
    pub fn lift(&self, window: Window) -> Result<()> {
        if self.paw {
            let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            self.c.configure_window(window, &above)?;
        }
        Ok(())
    }

    /// The desktops' names and which is shown.
    pub fn desktops(&self) -> (Vec<String>, usize) {
        let a = &self.a;
        let count = self
            .first(self.root, a._NET_NUMBER_OF_DESKTOPS)
            .unwrap_or(1);
        let names = self.text(self.root, a._NET_DESKTOP_NAMES);
        let mut names = names.split('\0');
        let names = (1..=count.min(64))
            .map(|n| match names.next() {
                Some(name) if !name.is_empty() => name.to_string(),
                _ => format!("Desktop {n}"),
            })
            .collect();
        let current = self.first(self.root, a._NET_CURRENT_DESKTOP).unwrap_or(0);
        (names, current as usize)
    }

    /// The desktops of a monitor. Where monitors have their own, the
    /// viewport of each is told to be its monitor's corner.
    pub fn desks(&self, monitor: Area) -> Desks {
        let a = &self.a;
        let (names, current) = self.desktops();
        let corners = self.words(self.root, a._NET_DESKTOP_VIEWPORT);
        let corners = corners.as_chunks::<2>().0;
        let own = corners.len() == names.len() && corners.iter().any(|c| *c != corners[0]);
        let here = |c: &[u32; 2]| (c[0] as i32, c[1] as i32) == (monitor.x, monitor.y);
        let numbers: Vec<usize> = (0..names.len())
            .filter(|&n| !own || here(&corners[n]))
            .collect();
        if !own || numbers.is_empty() {
            return Desks {
                numbers: (0..names.len()).collect(),
                names,
                current,
                own: false,
            };
        }
        let shown = self.words(self.root, a._PAW_SHOWN_DESKTOPS);
        let shown = std::iter::once(current).chain(shown.into_iter().map(|n| n as usize));
        let place = |n: usize| numbers.iter().position(|&m| m == n);
        Desks {
            names: numbers.iter().map(|&n| names[n].clone()).collect(),
            current: shown.into_iter().find_map(place).unwrap_or(0),
            numbers,
            own,
        }
    }

    /// A window; a popup is placed as asked and has no frame, and is
    /// see-through where the desktop blends windows.
    pub fn window(&self, area: Area, popup: bool, back: u32) -> Result<Surface<'_>> {
        let argb = self.argb.filter(|_| popup);
        let id = self.c.generate_id()?;
        let depth = if argb.is_some() { 32 } else { 24 };
        let mut values = CreateWindowAux::new()
            .override_redirect(u32::from(popup))
            .background_pixel(pixel(back, depth))
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::KEY_PRESS
                    | EventMask::STRUCTURE_NOTIFY,
            );
        if let Some((_, map)) = argb {
            // Not the parent's depth: X wants both set.
            values = values.border_pixel(0).colormap(map);
        }
        self.c.create_window(
            argb.map_or(x11rb::COPY_DEPTH_FROM_PARENT, |_| 32),
            id,
            self.root,
            area.x as i16,
            area.y as i16,
            area.w as u16,
            area.h as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            argb.map_or(x11rb::COPY_FROM_PARENT, |(visual, _)| visual),
            &values,
        )?;
        let kind = if popup {
            self.a._NET_WM_WINDOW_TYPE_DOCK
        } else {
            self.a._NET_WM_WINDOW_TYPE_NORMAL
        };
        self.set(id, self.a._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, &[kind])?;
        let pid = [std::process::id()];
        self.set(id, self.a._NET_WM_PID, AtomEnum::CARDINAL, &pid)?;
        Ok(Surface { x: self, id, depth })
    }

    /// The surface of a window made by [`X::window`].
    pub fn surface(&self, id: Window, popup: bool) -> Surface<'_> {
        let depth = if popup && self.argb.is_some() { 32 } else { 24 };
        Surface { x: self, id, depth }
    }

    /// Something to draw a frame into, as a popup of that size takes it.
    pub fn buffer(&self, w: i32, h: i32) -> Result<Surface<'_>> {
        let depth = if self.argb.is_some() { 32 } else { 24 };
        let id = self.c.generate_id()?;
        self.c
            .create_pixmap(depth, id, self.root, w as u16, h as u16)?;
        Ok(Surface { x: self, id, depth })
    }

    /// Where a window is on the screen, and its size.
    pub fn place(&self, window: Window) -> Option<Area> {
        let g = self.c.get_geometry(window).ok()?.reply().ok()?;
        let at = self.c.translate_coordinates(window, self.root, 0, 0).ok()?;
        let at = at.reply().ok()?;
        Some(Area {
            x: at.dst_x.into(),
            y: at.dst_y.into(),
            w: g.width.into(),
            h: g.height.into(),
        })
    }

    pub fn set(
        &self,
        window: Window,
        name: impl Into<Atom>,
        kind: impl Into<Atom>,
        value: &[u32],
    ) -> Result<()> {
        (self.c).change_property32(PropMode::REPLACE, window, name, kind, value)?;
        Ok(())
    }

    pub fn set_text(
        &self,
        window: Window,
        name: impl Into<Atom>,
        kind: impl Into<Atom>,
        value: &[u8],
    ) -> Result<()> {
        (self.c).change_property8(PropMode::REPLACE, window, name, kind, value)?;
        Ok(())
    }

    /// Its class (instance, then class) and title.
    pub fn name(&self, window: Window, class: &str, title: &str) -> Result<()> {
        let class = format!("paw-corners\0{class}\0");
        self.set_text(
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            class.as_bytes(),
        )?;
        self.set_text(
            window,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            title.as_bytes(),
        )?;
        let utf8 = self.a.UTF8_STRING;
        self.set_text(window, self.a._NET_WM_NAME, utf8, title.as_bytes())
    }

    fn font(&self, bold: bool, size: u16) -> Result<Font> {
        if let Some(&font) = self.fonts.borrow().get(&(bold, size)) {
            return Ok(font);
        }
        let weight = if bold { "bold" } else { "medium" };
        let font = self.c.generate_id()?;
        // PawShell's server has the system's own font under the first
        // name.
        let names = [
            format!("-*-helvetica-{weight}-r-normal--{size}-*-*-*-*-*-iso10646-1"),
            "-misc-fixed-medium-r-normal--13-120-75-75-c-70-iso10646-1".into(),
            "fixed".into(),
        ];
        let mut opened = false;
        for name in names {
            opened = self.c.open_font(font, name.as_bytes())?.check().is_ok();
            if opened {
                break;
            }
        }
        anyhow::ensure!(opened, "the X server has no fonts");
        self.fonts.borrow_mut().insert((bold, size), font);
        Ok(font)
    }

    /// Copies what a window shows, within the server. None without RENDER,
    /// or when there is nothing to copy.
    pub fn shot(&self, window: Window) -> Result<Option<Shot>> {
        let Some([rgb, argb]) = self.formats else {
            return Ok(None);
        };
        let Ok(g) = self.c.get_geometry(window)?.reply() else {
            return Ok(None);
        };
        let (w, h) = (g.width, g.height);
        let pixmap = self.c.generate_id()?;
        self.c.create_pixmap(24, pixmap, self.root, w, h)?;
        let picture = self.c.generate_id()?;
        let none = render::CreatePictureAux::new();
        self.c.render_create_picture(picture, pixmap, rgb, &none)?;
        let shot = Shot {
            pixmap,
            picture,
            w,
            h,
            small: false,
        };
        let taken = if g.depth == 24 {
            (self.c)
                .copy_area(window, pixmap, self.gcs[0], 0, 0, 0, 0, w, h)?
                .check()
        } else {
            // Its alpha is left behind: windows are shown opaque.
            let source = self.c.generate_id()?;
            self.c.render_create_picture(source, window, argb, &none)?;
            let done = self
                .c
                .render_composite(PictOp::SRC, source, 0u32, picture, 0, 0, 0, 0, 0, 0, w, h)?
                .check();
            self.c.render_free_picture(source)?;
            done
        };
        if taken.is_err() {
            self.forget(shot)?;
            return Ok(None);
        }
        Ok(Some(shot))
    }

    /// A copy as small as is enough for a desktop's picture, in place of it.
    pub fn shrink(&self, shot: Shot) -> Result<Shot> {
        const PART: u16 = 4;
        let Some([rgb, _]) = self.formats.filter(|_| !shot.small) else {
            return Ok(shot);
        };
        let (w, h) = ((shot.w / PART).max(1), (shot.h / PART).max(1));
        let pixmap = self.c.generate_id()?;
        self.c.create_pixmap(24, pixmap, self.root, w, h)?;
        let picture = self.c.generate_id()?;
        let none = render::CreatePictureAux::new();
        self.c.render_create_picture(picture, pixmap, rgb, &none)?;
        let on = self.surface(pixmap, false);
        on.picture(&shot, rect(0, 0, w.into(), h.into()), None)?;
        self.forget(shot)?;
        Ok(Shot {
            pixmap,
            picture,
            w,
            h,
            small: true,
        })
    }

    /// Another of the same, to be forgotten by itself.
    pub fn copy(&self, shot: &Shot) -> Result<Option<Shot>> {
        let Some([rgb, _]) = self.formats else {
            return Ok(None);
        };
        let (w, h) = (shot.w, shot.h);
        let pixmap = self.c.generate_id()?;
        self.c.create_pixmap(24, pixmap, self.root, w, h)?;
        let picture = self.c.generate_id()?;
        let none = render::CreatePictureAux::new();
        self.c.render_create_picture(picture, pixmap, rgb, &none)?;
        (self.c).copy_area(shot.pixmap, pixmap, self.gcs[0], 0, 0, 0, 0, w, h)?;
        Ok(Some(Shot {
            pixmap,
            picture,
            w,
            h,
            small: shot.small,
        }))
    }

    /// Asks for a window to be at a place, and of its size. It goes over the
    /// others where that is ours to say (as [`X::lift`]).
    pub fn put(&self, window: Window, to: Area, sized: bool) -> Result<()> {
        let mut aux = ConfigureWindowAux::new().x(to.x).y(to.y);
        if sized {
            aux = aux.width(to.w as u32).height(to.h as u32);
        }
        self.c.configure_window(window, &aux)?;
        Ok(())
    }

    pub fn forget(&self, shot: Shot) -> Result<()> {
        self.c.render_free_picture(shot.picture)?;
        self.c.free_pixmap(shot.pixmap)?;
        Ok(())
    }

    /// The keycode Escape has.
    pub fn escape(&self) -> Result<Keycode> {
        const ESCAPE: u32 = 0xff1b;
        let (min, max) = (self.c.setup().min_keycode, self.c.setup().max_keycode);
        let map = self.c.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = map.keysyms_per_keycode.max(1) as usize;
        (map.keysyms.chunks(per).position(|k| k.contains(&ESCAPE)))
            .map(|i| min + i as u8)
            .context("the keyboard has no Escape")
    }
}

fn formats(c: &RustConnection) -> Option<[Pictformat; 2]> {
    let known = c.query_extension(b"RENDER").ok()?.reply().ok()?;
    if !known.present {
        return None;
    }
    let version = c.render_query_version(0, 11).ok()?.reply().ok()?;
    // Scaling came with 0.6.
    if (version.major_version, version.minor_version) < (0, 6) {
        return None;
    }
    let all = c.render_query_pict_formats().ok()?.reply().ok()?.formats;
    let find = |depth, alpha| {
        all.iter()
            .find(|f| {
                let d = &f.direct;
                f.type_ == render::PictType::DIRECT
                    && (f.depth, d.alpha_mask) == (depth, alpha)
                    && (d.red_shift, d.green_shift, d.blue_shift) == (16, 8, 0)
            })
            .map(|f| f.id)
    };
    Some([find(24, 0)?, find(32, 0xff)?])
}

fn chars(text: &str) -> Vec<Char2b> {
    text.encode_utf16()
        .map(|u| Char2b {
            byte1: (u >> 8) as u8,
            byte2: u as u8,
        })
        .collect()
}

/// The pixel of a colour: with 32 bits, premultiplied.
fn pixel(color: u32, depth: u8) -> u32 {
    if depth != 32 {
        return color & 0xff_ffff;
    }
    let a = color >> 24;
    let part = |shift: u32| ((color >> shift & 0xff) * a / 255) << shift;
    a << 24 | part(16) | part(8) | part(0)
}

impl Surface<'_> {
    fn gc(&self) -> Gcontext {
        self.x.gcs[usize::from(self.depth == 32)]
    }

    fn color(&self, color: u32) -> Result<()> {
        let values = ChangeGCAux::new().foreground(pixel(color, self.depth));
        self.x.c.change_gc(self.gc(), &values)?;
        Ok(())
    }

    pub fn clear(&self) -> Result<()> {
        self.x.c.clear_area(false, self.id, 0, 0, 0, 0)?;
        Ok(())
    }

    /// A filled rectangle with round corners, in an opaque colour (its
    /// parts overlap).
    pub fn fill(&self, r: Rectangle, radius: i32, color: u32) -> Result<()> {
        let (gc, d) = (self.gc(), (radius * 2) as u16);
        self.color(color)?;
        let (w, h) = (i32::from(r.width), i32::from(r.height));
        let radius = radius.min(w / 2).min(h / 2);
        if radius <= 0 {
            self.x.c.poly_fill_rectangle(self.id, gc, &[r])?;
            return Ok(());
        }
        let (x, y) = (i32::from(r.x), i32::from(r.y));
        let d = d.min((radius * 2) as u16);
        let across = [
            rect(x + radius, y, w - 2 * radius, h),
            rect(x, y + radius, w, h - 2 * radius),
        ];
        self.x.c.poly_fill_rectangle(self.id, gc, &across)?;
        let (right, bottom) = (x + w - i32::from(d), y + h - i32::from(d));
        let arcs = [(x, y), (right, y), (x, bottom), (right, bottom)].map(|(x, y)| Arc {
            x: x as i16,
            y: y as i16,
            width: d,
            height: d,
            angle1: 0,
            angle2: 360 * 64,
        });
        self.x.c.poly_fill_arc(self.id, gc, &arcs)?;
        Ok(())
    }

    /// Filled, with an edge of another colour within it.
    pub fn framed(&self, r: Rectangle, radius: i32, edge: u32, inside: u32) -> Result<()> {
        self.fill(r, radius, edge)?;
        let line = self.x.px(1);
        let (x, y) = (i32::from(r.x) + line, i32::from(r.y) + line);
        let (w, h) = (i32::from(r.width), i32::from(r.height));
        let inner = rect(x, y, w - 2 * line, h - 2 * line);
        self.fill(inner, radius - line, inside)
    }

    pub fn lines(&self, points: &[(i32, i32)], width: i32, color: u32) -> Result<()> {
        self.color(color)?;
        let values = ChangeGCAux::new()
            .line_width(width.max(1) as u32)
            .cap_style(CapStyle::ROUND)
            .join_style(JoinStyle::ROUND);
        self.x.c.change_gc(self.gc(), &values)?;
        let points: Vec<Point> = (points.iter())
            .map(|&(x, y)| Point {
                x: x as i16,
                y: y as i16,
            })
            .collect();
        (self.x.c).poly_line(CoordMode::ORIGIN, self.id, self.gc(), &points)?;
        Ok(())
    }

    /// The text cut to fit `width`, and how wide it is then.
    pub fn fit(&self, text: &str, (size, bold): (i32, bool), width: i32) -> Result<(String, i32)> {
        let font = self.x.font(bold, self.x.px(size) as u16)?;
        let measure = |text: &str| -> Result<i32> {
            let r = self.x.c.query_text_extents(font, &chars(text))?.reply()?;
            Ok(r.overall_width)
        };
        let mut shown: String = text.chars().take(120).collect();
        let mut wide = measure(&shown)?;
        while wide > width && shown.chars().count() > 1 {
            // About as many as fit, then one less until they do.
            let count = shown.chars().count();
            let keep = (count as i32 * width / wide).clamp(1, count as i32 - 1) as usize;
            let cut: String = shown.chars().take(keep.saturating_sub(1).max(1)).collect();
            shown = format!("{}…", cut.trim_end_matches('…').trim_end());
            wide = measure(&shown)?;
            if keep <= 2 {
                break;
            }
        }
        Ok((shown, wide))
    }

    /// A line of text, cut to fit `width`, its middle at `y`. `align`: 0
    /// from `x` on, 0.5 around it.
    pub fn text(
        &self,
        at: (i32, i32),
        text: &str,
        font: (i32, bool),
        width: i32,
        align: f32,
        color: u32,
    ) -> Result<()> {
        let fitting = self.fit(text, font, width)?;
        self.fitting(at, &fitting, font, align, color)
    }

    /// The same, of a text that was made to fit before.
    pub fn fitting(
        &self,
        (x, y): (i32, i32),
        (shown, wide): &(String, i32),
        (size, bold): (i32, bool),
        align: f32,
        color: u32,
    ) -> Result<()> {
        let size = self.x.px(size);
        let font = self.x.font(bold, size as u16)?;
        self.color(color)?;
        let values = ChangeGCAux::new().font(font);
        self.x.c.change_gc(self.gc(), &values)?;
        let chars = chars(shown);
        let mut item = vec![chars.len() as u8, 0];
        item.extend(chars.iter().flat_map(|c| [c.byte1, c.byte2]));
        let left = x - (*wide as f32 * align).round() as i32;
        // The baseline that has capitals in the middle.
        let base = y + (size as f32 * 0.36).round() as i32;
        (self.x.c).poly_text16(self.id, self.gc(), left as i16, base as i16, &item)?;
        Ok(())
    }

    /// Pixels of 0xAARRGGBB rows.
    pub fn image(&self, width: u16, pixels: &[u32]) -> Result<()> {
        let height = (pixels.len() / width as usize) as u16;
        let lsb = self.x.c.setup().image_byte_order == ImageOrder::LSB_FIRST;
        let data: Vec<u8> = (pixels.iter().map(|&p| pixel(p, self.depth)))
            .flat_map(|p| {
                if lsb {
                    p.to_le_bytes()
                } else {
                    p.to_be_bytes()
                }
            })
            .collect();
        self.x.c.put_image(
            ImageFormat::Z_PIXMAP,
            self.id,
            self.gc(),
            width,
            height,
            0,
            0,
            0,
            self.depth,
            &data,
        )?;
        Ok(())
    }

    /// Lays a colour over what is there: see-through, unlike `fill`.
    pub fn tint(&self, r: Rectangle, color: u32) -> Result<()> {
        let c = &self.x.c;
        let Some([rgb, argb]) = self.x.formats else {
            return self.fill(r, 0, color | 0xff00_0000);
        };
        let onto = c.generate_id()?;
        let format = if self.depth == 32 { argb } else { rgb };
        c.render_create_picture(onto, self.id, format, &render::CreatePictureAux::new())?;
        // Premultiplied, 16 bits each.
        let p = pixel(color, 32);
        let part = |shift: u32| (p >> shift & 0xff) as u16 * 0x101;
        let color = render::Color {
            red: part(16),
            green: part(8),
            blue: part(0),
            alpha: part(24),
        };
        c.render_fill_rectangles(PictOp::OVER, onto, color, &[r])?;
        c.render_free_picture(onto)?;
        Ok(())
    }

    /// Copies all of it onto a window of its size and depth, at once.
    pub fn present(&self, window: Window, w: i32, h: i32) -> Result<()> {
        let (w, h) = (w as u16, h as u16);
        (self.x.c).copy_area(self.id, window, self.gc(), 0, 0, 0, 0, w, h)?;
        Ok(())
    }

    /// A window's picture, scaled into `r`; only what is within `clip`.
    pub fn picture(&self, shot: &Shot, r: Rectangle, clip: Option<Rectangle>) -> Result<()> {
        let c = &self.x.c;
        let Some([rgb, argb]) = self.x.formats else {
            return Ok(());
        };
        let fixed = |from: u16, to: u16| (f64::from(from) / f64::from(to.max(1)) * 65536.) as i32;
        let scale = Transform {
            matrix11: fixed(shot.w, r.width),
            matrix22: fixed(shot.h, r.height),
            matrix33: 1 << 16,
            ..Default::default()
        };
        c.render_set_picture_transform(shot.picture, scale)?;
        c.render_set_picture_filter(shot.picture, b"good", &[])?;
        let onto = c.generate_id()?;
        let format = if self.depth == 32 { argb } else { rgb };
        c.render_create_picture(onto, self.id, format, &render::CreatePictureAux::new())?;
        if let Some(clip) = clip {
            c.render_set_picture_clip_rectangles(onto, 0, 0, &[clip])?;
        }
        c.render_composite(
            PictOp::OVER,
            shot.picture,
            0u32,
            onto,
            0,
            0,
            0,
            0,
            r.x,
            r.y,
            r.width,
            r.height,
        )?;
        c.render_free_picture(onto)?;
        Ok(())
    }

    pub fn show(&self) -> Result<()> {
        self.x.c.map_window(self.id)?;
        self.x.c.flush()?;
        Ok(())
    }
}

/// Also says to the server that we know them: it must come first.
fn tells_gestures(c: &RustConnection) -> Result<bool> {
    anyhow::ensure!(c.query_extension(b"XInputExtension")?.reply()?.present);
    let version = c.xinput_xi_query_version(2, 4)?.reply()?;
    Ok((version.major_version, version.minor_version) >= (2, 4))
}

pub fn within(r: &Rectangle, x: i32, y: i32) -> bool {
    let area = Area {
        x: r.x.into(),
        y: r.y.into(),
        w: r.width.into(),
        h: r.height.into(),
    };
    area.contains((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn see_through_colours_are_premultiplied() {
        assert_eq!(pixel(0x80ff_4000, 32), 0x8080_2000);
        assert_eq!(pixel(0xff12_3456, 32), 0xff12_3456);
        assert_eq!(pixel(0x80ff_4000, 24), 0x00ff_4000);
    }

    #[test]
    fn text_is_told_from_the_accent() {
        assert_eq!(text_on(0xff00_5fb8), 0xffff_ffff);
        assert_eq!(text_on(0xffff_d060), 0xff1c_1d21);
    }
}
