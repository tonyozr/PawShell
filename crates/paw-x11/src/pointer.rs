//! Shake the mouse and the cursor grows (`paw_pointer`), on X11.
//!
//! A thread with a connection of its own. While the mouse rests it waits
//! for one raw motion event (XInput 2) and costs nothing; while it moves
//! the pointer is asked for, a hundred times a second at most, whatever
//! the mouse's own rate is.
//!
//! X cannot scale the cursor, so a click-through window with its picture
//! follows the pointer, and the cursor itself is hidden with XFixes: if
//! the shell dies meanwhile, the X server shows it again by itself.
//!
//! It does not grow while a mouse button is held, while the cursor is
//! hidden, and over a full-screen app (a game, most often). Programs hide
//! the cursor by an empty picture, games too, and that is seen here. X does
//! not tell when one uses `XFixesHideCursor` instead (`unclutter`), but
//! those show it again as soon as the mouse moves.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::Thread;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use paw_pointer::{Finder, Image, Picture, Sample, Shape, TALL, theme};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux,
    ConnectionExt as _, CreateGCAux, CreateWindowAux, Gcontext, ImageFormat, MapState, PropMode,
    Rectangle, StackMode, VisualClass, Visualid, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::atoms::Atoms;
use crate::roles::RoleClient;

/// How often the pointer is asked for while it moves.
const STEP: Duration = Duration::from_millis(8);
/// Still for so long: wait for the next motion event.
const STILL: Duration = Duration::from_millis(400);
/// Buttons 4 to 7 are the wheel; the others are held.
const WHEEL: u32 = 0b1111_0000;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether shaking the mouse makes the cursor grow. The thread starts when
/// it is first wanted.
pub fn set_shake_to_find(on: bool) {
    static THREAD: OnceLock<Option<Thread>> = OnceLock::new();
    ENABLED.store(on, Ordering::Relaxed);
    if !on && THREAD.get().is_none() {
        return;
    }
    let thread = THREAD.get_or_init(|| {
        let thread = std::thread::Builder::new()
            .name("paw-pointer".into())
            .spawn(|| {
                if let Err(err) = Watch::connect().and_then(|mut watch| watch.run()) {
                    log::warn!("shake to find the pointer is not available: {err:#}");
                }
            });
        thread.ok().map(|handle| handle.thread().clone())
    });
    if let Some(thread) = thread {
        thread.unpark();
    }
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

struct Watch {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
    /// What is full-screen, whether there is a compositor.
    roles: RoleClient,
    /// The master pointer.
    device: u16,
    overlay: Overlay,
    /// Physical px in a logical one.
    unit: f32,
    themes: Vec<String>,
}

/// The window with the grown cursor.
struct Overlay {
    window: Window,
    gc: Gcontext,
    picture: Option<Picture>,
    /// The real cursor is hidden and the window shown.
    shown: bool,
    /// What the window shows, and where.
    drawn: Option<f32>,
    at: Option<(i32, i32)>,
    composited: bool,
}

impl Watch {
    fn connect() -> anyhow::Result<Self> {
        let (conn, screen) = RustConnection::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let version = conn.xinput_xi_query_version(2, 2)?.reply()?;
        anyhow::ensure!(
            (version.major_version, version.minor_version) >= (2, 1),
            "raw events need XInput 2.1"
        );
        let version = conn.xfixes_query_version(5, 0)?.reply()?;
        anyhow::ensure!(version.major_version >= 4, "hiding needs XFixes 4");
        let device = master_pointer(&conn)?;
        let mask = xfixes::CursorNotifyMask::DISPLAY_CURSOR;
        conn.xfixes_select_cursor_input(root, mask)?;
        let atoms = Atoms::new(&conn)?.reply()?;
        let overlay = Overlay::new(&conn, screen, &atoms)?;
        Ok(Self {
            root,
            atoms,
            roles: RoleClient::connect(None)?,
            device,
            overlay,
            unit: 1.,
            themes: Vec::new(),
            conn,
        })
    }

    fn run(&mut self) -> anyhow::Result<()> {
        loop {
            while !enabled() {
                std::thread::park();
            }
            self.select_motion(true)?;
            while !matches!(
                self.conn.wait_for_event()?,
                Event::XinputRawMotion(_) | Event::XinputRawTouchUpdate(_)
            ) {}
            self.select_motion(false)?;
            if enabled() {
                self.read_settings();
                self.follow()?;
            }
        }
    }

    fn select_motion(&self, on: bool) -> anyhow::Result<()> {
        let mask = if on {
            xinput::XIEventMask::RAW_MOTION
        } else {
            xinput::XIEventMask::from(0u32)
        };
        let mask = xinput::EventMask {
            deviceid: 1, // all master devices
            mask: vec![mask],
        };
        self.conn.xinput_xi_select_events(self.root, &[mask])?;
        self.conn.flush()?;
        Ok(())
    }

    /// The display's scale and cursor theme, as they are now.
    fn read_settings(&mut self) {
        let Ok(resources) = x11rb::resource_manager::new_from_default(&self.conn) else {
            return;
        };
        let dpi: Option<f32> = resources.get_value("Xft.dpi", "").ok().flatten();
        self.unit = dpi.map_or(1., |dpi| dpi / 96.).clamp(1., 4.);
        let own = std::env::var("XCURSOR_THEME").ok();
        let theirs = resources.get_string("Xcursor.theme", "").map(String::from);
        self.themes = own.into_iter().chain(theirs).collect();
        self.themes.push("default".into());
        self.themes.push("Adwaita".into());
        self.themes.dedup();
    }

    /// While the mouse moves, and until the cursor is its own size again.
    fn follow(&mut self) -> anyhow::Result<()> {
        let mut finder = Finder::default();
        let mut last = None;
        let mut moved = Instant::now();
        loop {
            let mut changed = false;
            while let Some(event) = self.conn.poll_for_event()? {
                changed |= matches!(event, Event::XfixesCursorNotify(_));
            }
            let pointer = self.conn.xinput_xi_query_pointer(self.root, self.device)?;
            let pointer = pointer.reply()?;
            let at = (pointer.root_x >> 16, pointer.root_y >> 16);
            let held = pointer.buttons.first().is_some_and(|b| b & !WHEEL != 0)
                || pointer.buttons.iter().skip(1).any(|b| *b != 0);
            let now = Instant::now();
            if last.replace(at) != Some(at) {
                moved = now;
            }
            let sample = Sample {
                at,
                pressed: held,
                unit: self.unit,
            };
            let mut grown = finder.tick(now, sample, || self.free(at).unwrap_or(false));
            if !enabled() {
                grown = 0.;
            }
            if grown > 0. && (changed || self.overlay.picture.is_none()) {
                self.overlay.picture = self.picture()?;
                self.overlay.drawn = None;
                // Hidden meanwhile: by typing, by a game that starts.
                if self.overlay.picture.is_none() {
                    finder.stop();
                    grown = 0.;
                }
            }
            if grown > 0. {
                self.overlay.show(&self.conn, self.root, at, grown, || {
                    self.roles.compositing()
                })?;
            } else {
                self.overlay.hide(&self.conn, self.root)?;
                if now - moved > STILL || !enabled() {
                    return Ok(());
                }
            }
            std::thread::sleep(STEP);
        }
    }

    /// Whether the pointer at `at` is the user's to look for.
    fn free(&self, at: (i32, i32)) -> anyhow::Result<bool> {
        let cursor = self.conn.xfixes_get_cursor_image()?.reply();
        // No cursor at all is an error.
        let Ok(cursor) = cursor else {
            return Ok(false);
        };
        let (w, h) = (cursor.width, cursor.height);
        if image(w, h, (cursor.xhot, cursor.yhot), &cursor.cursor_image).is_blank() {
            return Ok(false);
        }
        let holds = |(x, y, w, h): (i32, i32, i32, i32)| {
            at.0 >= x && at.0 < x + w && at.1 >= y && at.1 < y + h
        };
        // An error is a window that has just gone (window managers may still
        // call it the active one): nothing full-screen then.
        let fullscreen = self.roles.fullscreen().unwrap_or_default();
        if fullscreen.into_iter().any(holds) {
            return Ok(false);
        }
        Ok(!self.taken_over(holds)?)
    }

    /// Whether a window the window manager does not know of has the whole
    /// monitor: a game that goes past it, a screen locker.
    fn taken_over(&self, holds: impl Fn((i32, i32, i32, i32)) -> bool) -> anyhow::Result<bool> {
        let c = &self.conn;
        let window = c.query_pointer(self.root)?.reply()?.child;
        if window == x11rb::NONE {
            return Ok(false);
        }
        let (seen, place) = (c.get_window_attributes(window)?, c.get_geometry(window)?);
        let (Ok(seen), Ok(place)) = (seen.reply(), place.reply()) else {
            return Ok(false);
        };
        if !seen.override_redirect || seen.map_state != MapState::VIEWABLE {
            return Ok(false);
        }
        let (x, y) = (i32::from(place.x), i32::from(place.y));
        let (right, bottom) = (x + i32::from(place.width), y + i32::from(place.height));
        let monitors = self.roles.monitors().map(|m| m.0).unwrap_or_default();
        let Some(m) = monitors.into_iter().map(|m| m.1).find(|m| holds(*m)) else {
            return Ok(false);
        };
        if x > m.0 || y > m.1 || right < m.0 + m.2 || bottom < m.1 + m.3 {
            return Ok(false);
        }
        // Window managers' frames are such windows too: around a maximized
        // one it covers the monitor as well. And ours (menus) are no games.
        Ok(!self.is_frame(window, 3)? && !self.is_ours(window)?)
    }

    fn is_frame(&self, window: Window, depth: u32) -> anyhow::Result<bool> {
        let any = AtomEnum::ANY;
        let state = self
            .conn
            .get_property(false, window, self.atoms.WM_STATE, any, 0, 1)?;
        if state.reply().is_ok_and(|state| state.format != 0) {
            return Ok(true);
        }
        if depth == 0 {
            return Ok(false);
        }
        let Ok(tree) = self.conn.query_tree(window)?.reply() else {
            return Ok(false);
        };
        for child in tree.children {
            if self.is_frame(child, depth - 1)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn is_ours(&self, window: Window) -> anyhow::Result<bool> {
        let (pid, kind) = (self.atoms._NET_WM_PID, AtomEnum::CARDINAL);
        let pid = self.conn.get_property(false, window, pid, kind, 0, 1)?;
        let pid = pid.reply().ok().and_then(|p| p.value32()?.next());
        Ok(pid == Some(std::process::id()))
    }

    /// The cursor shown now, ready to grow. `None`: it is hidden.
    fn picture(&self) -> anyhow::Result<Option<Picture>> {
        let Ok(cursor) = self.conn.xfixes_get_cursor_image_and_name()?.reply() else {
            return Ok(None);
        };
        let hot = (cursor.xhot, cursor.yhot);
        let image = image(cursor.width, cursor.height, hot, &cursor.cursor_image);
        let name = String::from_utf8_lossy(&cursor.name);
        let (shape, drawing) = if name.is_empty() {
            (image.shape(), None)
        } else {
            (theme::shape(&name), theme::find(&self.themes, &name))
        };
        // Our arrow stands in for a cursor nobody knows.
        let shape = match (shape, &drawing) {
            (Shape::Other, None) => image.shape(),
            _ => shape,
        };
        Ok(Picture::new(&image, 1., shape, drawing, TALL * self.unit))
    }
}

fn image(width: u16, height: u16, hot: (u16, u16), argb: &[u32]) -> Image {
    Image {
        width: width.into(),
        height: height.into(),
        hot: (hot.0.into(), hot.1.into()),
        bgra: argb.iter().flat_map(|p| p.to_le_bytes()).collect(),
    }
}

/// The pointer the user moves: the master one, the first if there are more.
fn master_pointer(conn: &RustConnection) -> anyhow::Result<u16> {
    let all = conn.xinput_xi_query_device(1u16)?.reply()?.infos; // masters
    let pointer = all
        .iter()
        .find(|d| d.type_ == xinput::DeviceType::MASTER_POINTER);
    Ok(pointer.context("no pointer")?.deviceid)
}

/// A visual with an alpha channel.
fn alpha_visual(conn: &RustConnection, screen: usize) -> Option<Visualid> {
    let depths = &conn.setup().roots[screen].allowed_depths;
    let visuals = &depths.iter().find(|d| d.depth == 32)?.visuals;
    let usual = |v: &&x11rb::protocol::xproto::Visualtype| {
        v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xff_0000 && v.blue_mask == 0xff
    };
    Some(visuals.iter().find(usual)?.visual_id)
}

impl Overlay {
    fn new(conn: &RustConnection, screen: usize, atoms: &Atoms) -> anyhow::Result<Self> {
        let root = conn.setup().roots[screen].root;
        let visual = alpha_visual(conn, screen).context("no visual with alpha")?;
        let colormap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, colormap, root, visual)?;
        let window = conn.generate_id()?;
        let look = CreateWindowAux::new()
            .colormap(colormap)
            .border_pixel(0)
            .background_pixel(0)
            .override_redirect(1);
        let class = WindowClass::INPUT_OUTPUT;
        conn.create_window(32, window, root, 0, 0, 1, 1, 0, class, visual, &look)?;
        // Compositors give a picture that is dragged no shadow and no
        // rounded corners (packaging/picom.conf), as fits this one.
        conn.change_property32(
            PropMode::REPLACE,
            window,
            atoms._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[atoms._NET_WM_WINDOW_TYPE_DND],
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"pawshell-pointer\0PawShell\0",
        )?;
        // Clicks go through it.
        let (set, input, order) = (shape::SO::SET, shape::SK::INPUT, ClipOrdering::UNSORTED);
        conn.shape_rectangles(set, input, order, window, 0, 0, &[])?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, window, &CreateGCAux::new())?;
        conn.flush()?;
        Ok(Self {
            window,
            gc,
            picture: None,
            shown: false,
            drawn: None,
            at: None,
            composited: true,
        })
    }

    fn show(
        &mut self,
        conn: &RustConnection,
        root: Window,
        at: (i32, i32),
        grown: f32,
        composited: impl FnOnce() -> bool,
    ) -> anyhow::Result<()> {
        let Some(picture) = &self.picture else {
            return Ok(());
        };
        let hot = picture.hot();
        let place = (at.0 - hot.0, at.1 - hot.1);
        let redraw = self.drawn != Some(grown);
        if self.shown && !redraw && self.at == Some(place) {
            return Ok(());
        }
        if !self.shown {
            self.composited = composited();
        }
        let (width, height) = picture.size();
        let configure = ConfigureWindowAux::new()
            .x(place.0)
            .y(place.1)
            .width(width)
            .height(height)
            .stack_mode(StackMode::ABOVE);
        conn.configure_window(self.window, &configure)?;
        if redraw {
            self.draw(conn, &picture.draw(grown), width, height)?;
        }
        if !self.shown {
            conn.map_window(self.window)?;
            conn.xfixes_hide_cursor(root)?;
        }
        conn.flush()?;
        (self.shown, self.drawn, self.at) = (true, Some(grown), Some(place));
        Ok(())
    }

    /// Draws by way of the window's background: it is there as soon as the
    /// window is, and changes at once.
    fn draw(
        &self,
        conn: &RustConnection,
        bgra: &[u8],
        width: u32,
        height: u32,
    ) -> anyhow::Result<()> {
        let mut data = bgra.to_vec();
        if !self.composited {
            // Nothing shows through: the window is cut to the picture.
            let (set, kind) = (shape::SO::SET, shape::SK::BOUNDING);
            let order = ClipOrdering::YX_BANDED;
            let cut = opaque(&mut data, width);
            conn.shape_rectangles(set, kind, order, self.window, 0, 0, &cut)?;
        } else if !self.shown {
            // Perhaps cut before a compositor came.
            let (set, kind) = (shape::SO::SET, shape::SK::BOUNDING);
            conn.shape_mask(set, kind, self.window, 0, 0, x11rb::NONE)?;
        }
        if conn.setup().image_byte_order != x11rb::protocol::xproto::ImageOrder::LSB_FIRST {
            data.as_chunks_mut::<4>()
                .0
                .iter_mut()
                .for_each(|p| p.reverse());
        }
        let (w, h) = (width as u16, height as u16);
        let pixmap = conn.generate_id()?;
        conn.create_pixmap(32, pixmap, self.window, w, h)?;
        let format = ImageFormat::Z_PIXMAP;
        conn.put_image(format, pixmap, self.gc, w, h, 0, 0, 0, 32, &data)?;
        let look = ChangeWindowAttributesAux::new().background_pixmap(pixmap);
        conn.change_window_attributes(self.window, &look)?;
        conn.free_pixmap(pixmap)?;
        conn.clear_area(false, self.window, 0, 0, 0, 0)?;
        Ok(())
    }

    fn hide(&mut self, conn: &RustConnection, root: Window) -> anyhow::Result<()> {
        if self.shown {
            // The cursor first: it is never missing.
            conn.xfixes_show_cursor(root)?;
            conn.unmap_window(self.window)?;
            conn.flush()?;
        }
        (self.shown, self.drawn, self.at) = (false, None, None);
        self.picture = None;
        Ok(())
    }
}

/// Makes premultiplied pixels opaque, and says which of them there are: a
/// rectangle for each run in a row.
fn opaque(bgra: &mut [u8], width: u32) -> Vec<Rectangle> {
    let mut runs: Vec<Rectangle> = Vec::new();
    for (y, row) in bgra.chunks_exact_mut(width as usize * 4).enumerate() {
        let mut run = false;
        for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let a = u32::from(p[3]);
            if a < 128 {
                run = false;
                continue;
            }
            for c in p.iter_mut() {
                *c = (u32::from(*c) * 255 / a).min(255) as u8;
            }
            match runs.last_mut() {
                Some(last) if run => last.width += 1,
                _ => runs.push(Rectangle {
                    x: x as i16,
                    y: y as i16,
                    width: 1,
                    height: 1,
                }),
            }
            run = true;
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_to_what_is_seen() {
        let (none, half, full) = ([0; 4], [64, 64, 64, 128], [9, 9, 9, 255]);
        let faint = [10, 10, 10, 60];
        let mut bgra = [none, full, half, faint, full, full, none, none].concat();
        let runs = opaque(&mut bgra, 4);
        let runs: Vec<_> = runs.iter().map(|r| (r.x, r.y, r.width)).collect();
        assert_eq!(runs, [(1, 0, 2), (0, 1, 2)]);
        assert_eq!(bgra[8..12], [127, 127, 127, 255]);
    }
}
