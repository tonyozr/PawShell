//! What every dockapp does to be one (`docs/WIDGETS.md`, The dockapp
//! protocol): a leader
//! window that is never shown, mapped withdrawn, with an icon window that
//! is; its class and the command that starts it again; and PawShell's
//! `_PAW_WIDGET` for widgets that redraw at any size. Then the loop: draw
//! when shown, resized, clicked, and every tick.

use std::error::Error;
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// WM_HINTS flags.
const STATE_HINT: u32 = 1 << 1;
const ICON_WINDOW_HINT: u32 = 1 << 3;
const WINDOW_GROUP_HINT: u32 = 1 << 6;
const WITHDRAWN_STATE: u32 = 0;

/// `_PAW_WIDGET` flag: redraws at any of its sizes.
pub const RESIZABLE: u32 = 1;

/// `_PAW_WIDGET`: flags, plate colour (0xAARRGGBB; 0: the shell's),
/// sizes in 64 px cells, the first to start at.
pub type WidgetHint<'a> = (u32, u32, &'a [(u8, u8)]);
/// A line from one point to another.
pub type Segment = ((f32, f32), (f32, f32));

pub struct Spec<'a> {
    pub instance: &'a str,
    pub class: &'a str,
    pub size: (u16, u16),
    /// 32-bit: see-through where it draws nothing (the shell's plate, or
    /// the one it asks for, shows).
    pub argb: bool,
    pub background: u32,
    pub events: xproto::EventMask,
    pub widget: Option<WidgetHint<'a>>,
}

pub struct DockApp {
    pub conn: RustConnection,
    /// The window shown: drawn into.
    pub icon: u32,
    pub gc: u32,
    /// Its depth (24, or 32 for see-through ones).
    pub depth: u8,
}

pub fn atom(conn: &RustConnection, name: &str) -> Result<u32> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

/// This machine's name, for WM_CLIENT_MACHINE.
fn hostname() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/proc/sys/kernel/hostname"))
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn open(spec: &Spec) -> Result<DockApp> {
    let (conn, screen) = RustConnection::connect(None)?;
    let screen = conn.setup().roots[screen].clone();
    let root = screen.root;

    let leader = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        leader,
        root,
        0,
        0,
        1,
        1,
        0,
        xproto::WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &xproto::CreateWindowAux::new(),
    )?;

    let icon = conn.generate_id()?;
    let aux = xproto::CreateWindowAux::new()
        .background_pixel(spec.background)
        .border_pixel(0)
        .event_mask(
            spec.events | xproto::EventMask::EXPOSURE | xproto::EventMask::STRUCTURE_NOTIFY,
        );
    let visual32 = spec
        .argb
        .then(|| {
            screen
                .allowed_depths
                .iter()
                .find(|d| d.depth == 32)
                .and_then(|d| d.visuals.first())
                .map(|v| v.visual_id)
        })
        .flatten();
    let depth = match visual32 {
        Some(visual) => {
            let colormap = conn.generate_id()?;
            conn.create_colormap(xproto::ColormapAlloc::NONE, colormap, root, visual)?;
            conn.create_window(
                32,
                icon,
                root,
                0,
                0,
                spec.size.0,
                spec.size.1,
                0,
                xproto::WindowClass::INPUT_OUTPUT,
                visual,
                &aux.colormap(colormap),
            )?;
            32
        }
        None => {
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                icon,
                root,
                0,
                0,
                spec.size.0,
                spec.size.1,
                0,
                xproto::WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &aux,
            )?;
            screen.root_depth
        }
    };

    let class = format!("{}\0{}\0", spec.instance, spec.class);
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        class.as_bytes(),
    )?;
    // The command that starts it again: this program, by its full path.
    let mut command: Vec<String> = std::env::args().collect();
    if let Ok(exe) = std::env::current_exe() {
        command[0] = exe.to_string_lossy().into_owned();
    }
    let mut bytes = Vec::new();
    for arg in &command {
        bytes.extend_from_slice(arg.as_bytes());
        bytes.push(0);
    }
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_COMMAND,
        AtomEnum::STRING,
        &bytes,
    )?;
    conn.change_property8(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_CLIENT_MACHINE,
        AtomEnum::STRING,
        hostname().as_bytes(),
    )?;
    conn.change_property32(
        PropMode::REPLACE,
        leader,
        atom(&conn, "_NET_WM_PID")?,
        AtomEnum::CARDINAL,
        &[std::process::id()],
    )?;
    if let Some((flags, plate, sizes)) = spec.widget {
        let mut data = vec![1, flags, plate];
        data.extend(sizes.iter().map(|&(c, r)| ((c as u32) << 8) | r as u32));
        conn.change_property32(
            PropMode::REPLACE,
            leader,
            atom(&conn, "_PAW_WIDGET")?,
            AtomEnum::CARDINAL,
            &data,
        )?;
    }
    conn.change_property32(
        PropMode::REPLACE,
        leader,
        AtomEnum::WM_HINTS,
        AtomEnum::WM_HINTS,
        &[
            STATE_HINT | ICON_WINDOW_HINT | WINDOW_GROUP_HINT,
            0,
            WITHDRAWN_STATE,
            0,
            icon,
            0,
            0,
            0,
            leader,
        ],
    )?;
    let gc = conn.generate_id()?;
    conn.create_gc(gc, icon, &xproto::CreateGCAux::new().graphics_exposures(0))?;
    // The leader, not the icon: the dock shows the icon.
    conn.map_window(leader)?;
    conn.flush()?;
    Ok(DockApp {
        conn,
        icon,
        gc,
        depth,
    })
}

/// A widget: how it looks, drawn at a size.
pub trait Widget {
    fn spec(&self) -> Spec<'static>;
    /// How often it changes on its own.
    fn tick(&self) -> Duration {
        Duration::from_secs(1)
    }
    /// Whether what it shows changed since it was drawn (checked often).
    fn changed(&mut self) -> bool {
        false
    }
    fn draw(&mut self, app: &DockApp, size: (u16, u16)) -> Result;
    /// A button pressed at (x, y): whether to draw again.
    fn press(&mut self, _button: u8, _x: i16, _y: i16) -> bool {
        false
    }
}

/// Runs a widget until its window or connection goes.
pub fn run(mut widget: impl Widget) -> Result {
    let spec = widget.spec();
    let app = open(&spec)?;
    let mut size = spec.size;
    let mut drawn: Option<Instant> = None;
    loop {
        let mut redraw = false;
        while let Some(event) = app.conn.poll_for_event()? {
            match event {
                Event::Expose(e) if e.count == 0 => redraw = true,
                Event::ConfigureNotify(e) if e.window == app.icon => {
                    if (e.width, e.height) != size {
                        size = (e.width, e.height);
                        redraw = true;
                    }
                }
                Event::ButtonPress(e) => {
                    redraw |= widget.press(e.detail, e.event_x, e.event_y);
                }
                Event::DestroyNotify(e) if e.window == app.icon => return Ok(()),
                _ => {}
            }
        }
        let due = drawn.is_none_or(|t| t.elapsed() >= widget.tick());
        if redraw || due || widget.changed() {
            widget.draw(&app, size)?;
            app.conn.flush()?;
            drawn = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl DockApp {
    /// Everything drawn before goes (to the window's background).
    pub fn clear(&self) -> Result {
        self.conn.clear_area(false, self.icon, 0, 0, 0, 0)?;
        Ok(())
    }

    pub fn color(&self, pixel: u32) -> Result {
        self.conn
            .change_gc(self.gc, &xproto::ChangeGCAux::new().foreground(pixel))?;
        Ok(())
    }

    /// A pen: colour, width, round ends.
    pub fn pen(&self, pixel: u32, width: f32) -> Result {
        self.conn.change_gc(
            self.gc,
            &xproto::ChangeGCAux::new()
                .foreground(pixel)
                .line_width(width.round().max(1.) as u32)
                .cap_style(xproto::CapStyle::ROUND)
                .join_style(xproto::JoinStyle::ROUND),
        )?;
        Ok(())
    }

    /// A core font by pixel size (the server picks the face it has). Our
    /// server has every size; Xorg's Helvetica is bitmaps of a few sizes:
    /// then the nearest it has, not larger if it can, else `fixed`.
    pub fn font(&self, bold: bool, pixels: u16) -> Result<u32> {
        let weight = if bold { "bold" } else { "medium" };
        let pixels = pixels.max(6);
        let pattern =
            |size: &str| format!("-*-helvetica-{weight}-r-normal--{size}-*-*-*-*-*-iso8859-1");
        let font = self.conn.generate_id()?;
        if self
            .conn
            .open_font(font, pattern(&pixels.to_string()).as_bytes())?
            .check()
            .is_ok()
        {
            return Ok(font);
        }
        // XLFD: "-foundry-family-weight-slant-width-style-pixels-...".
        let sizes: Vec<u16> = self
            .conn
            .list_fonts(400, pattern("*").as_bytes())?
            .reply()?
            .names
            .iter()
            .filter_map(|n| {
                String::from_utf8_lossy(&n.name)
                    .split('-')
                    .nth(7)?
                    .parse()
                    .ok()
            })
            .filter(|&s| s > 0)
            .collect();
        let nearest = sizes
            .iter()
            .copied()
            .filter(|&s| s <= pixels)
            .max()
            .or_else(|| sizes.iter().copied().min());
        if let Some(size) = nearest
            && self
                .conn
                .open_font(font, pattern(&size.to_string()).as_bytes())?
                .check()
                .is_ok()
        {
            return Ok(font);
        }
        self.conn.open_font(font, b"fixed")?.check()?;
        Ok(font)
    }

    pub fn close_font(&self, font: u32) -> Result {
        self.conn.close_font(font)?;
        Ok(())
    }

    pub fn text_width(&self, font: u32, text: &str) -> Result<i16> {
        let chars: Vec<xproto::Char2b> = text
            .bytes()
            .map(|b| xproto::Char2b { byte1: 0, byte2: b })
            .collect();
        Ok(self
            .conn
            .query_text_extents(font, &chars)?
            .reply()?
            .overall_width as i16)
    }

    /// Text with its baseline at y; `align` 0 left, 0.5 centred, 1 right of x.
    pub fn text(&self, font: u32, x: i16, y: i16, text: &str, align: f32) -> Result {
        if text.is_empty() {
            return Ok(());
        }
        self.conn
            .change_gc(self.gc, &xproto::ChangeGCAux::new().font(font))?;
        let width = if align == 0. {
            0
        } else {
            self.text_width(font, text)?
        };
        let x = x - (width as f32 * align).round() as i16;
        let mut item = vec![text.len().min(254) as u8, 0];
        item.extend(text.bytes().take(254));
        self.conn.poly_text8(self.icon, self.gc, x, y, &item)?;
        Ok(())
    }

    /// A filled circle.
    pub fn disc(&self, cx: f32, cy: f32, r: f32) -> Result {
        self.conn
            .poly_fill_arc(self.icon, self.gc, &[arc(cx, cy, r, 0., 360.)])?;
        Ok(())
    }

    /// An arc of a circle, with the pen: from `start` degrees (0 at three
    /// o'clock, counter-clockwise) over `extent`.
    pub fn ring(&self, cx: f32, cy: f32, r: f32, start: f32, extent: f32) -> Result {
        self.conn
            .poly_arc(self.icon, self.gc, &[arc(cx, cy, r, start, extent)])?;
        Ok(())
    }

    pub fn line(&self, points: &[(f32, f32)]) -> Result {
        let points: Vec<xproto::Point> = points
            .iter()
            .map(|&(x, y)| xproto::Point {
                x: x.round() as i16,
                y: y.round() as i16,
            })
            .collect();
        self.conn
            .poly_line(xproto::CoordMode::ORIGIN, self.icon, self.gc, &points)?;
        Ok(())
    }

    pub fn segments(&self, lines: &[Segment]) -> Result {
        let segments: Vec<xproto::Segment> = lines
            .iter()
            .map(|&((x1, y1), (x2, y2))| xproto::Segment {
                x1: x1.round() as i16,
                y1: y1.round() as i16,
                x2: x2.round() as i16,
                y2: y2.round() as i16,
            })
            .collect();
        self.conn.poly_segment(self.icon, self.gc, &segments)?;
        Ok(())
    }

    /// A picture of 0xRRGGBB pixels, `width` wide, at (x, y).
    pub fn put(&self, x: i16, y: i16, width: u16, pixels: &[u32]) -> Result {
        let height = (pixels.len() / width.max(1) as usize) as u16;
        let data: Vec<u8> = pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
        self.conn.put_image(
            xproto::ImageFormat::Z_PIXMAP,
            self.icon,
            self.gc,
            width,
            height,
            x,
            y,
            0,
            self.depth,
            &data,
        )?;
        Ok(())
    }
}

fn arc(cx: f32, cy: f32, r: f32, start: f32, extent: f32) -> xproto::Arc {
    xproto::Arc {
        x: (cx - r).round() as i16,
        y: (cy - r).round() as i16,
        width: (2. * r).round() as u16,
        height: (2. * r).round() as u16,
        angle1: (start * 64.).round() as i16,
        angle2: (extent * 64.).round() as i16,
    }
}
