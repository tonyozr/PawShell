//! The X11 core protocol, the part clients need to see, read and move the
//! platform's windows and to show windows of their own (drawn with core
//! primitives and core fonts, or as images: toolkits that render
//! themselves, GPUI's included). Extensions: BIG-REQUESTS, and what
//! today's toolkits will not start without: XKEYBOARD (`xkb`), XInput 2
//! (`xinput`), SYNC (`sync`), Present (`present`). Requests it does not
//! know are ignored (or answered with BadImplementation when the client
//! waits for a reply), so clients carry on instead of hanging.

mod activity;
mod desktop;
pub(crate) mod desktops;
mod dockapp;
mod gestures;
mod glx;
mod grabs;
mod present;
mod randr;
mod render;
mod shape;
mod sync;
mod tray;
mod xinput;
mod xkb;

pub use desktops::HostAction;
pub use dockapp::{DockApp, WidgetHints};
pub use shape::Rect as ShapeRect;
pub use tray::TrayApp;

use paw_core::activity::Party;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use crate::atoms::Atoms;
use crate::auth;

use crate::draw::{self, Bitmap, FontMetrics, FontSpec, Fonts, Op, Pen, Pixel};
use crate::keymap;
use crate::native::{Action, Native, NativeWindow, Rect};
use crate::xsettings::{self, Look};

// Server-owned resource ids (clients get their own ranges, see `setup`).
pub(crate) const ROOT: u32 = 0x100;
const COLORMAP: u32 = 0x101;
const VISUAL: u32 = 0x102;
/// The 32-bit ARGB visual (windows with alpha).
const VISUAL32: u32 = 0x103;
/// Ours: the requestor when X clients' CLIPBOARD goes to the host.
const SERVER_WINDOW: u32 = 0x104;
/// Extensions' major opcodes.
const BIG_REQUESTS: u8 = 128;
const XKB: u8 = 129;
const XINPUT: u8 = 130;
const SYNC: u8 = 131;
const PRESENT: u8 = 132;
const XGE: u8 = 133;
const RANDR: u8 = 134;
const GLX: u8 = 135;
const SHAPE: u8 = 136;
const RENDER: u8 = 137;
/// Their first event codes (XInput 1 has 17 events, SYNC 2, XKB 1,
/// RandR 2)...
const XINPUT_EVENT: u8 = 66;
const SYNC_EVENT: u8 = 83;
const XKB_EVENT: u8 = 85;
const RANDR_EVENT: u8 = 86;
/// GLX has 2.
const GLX_EVENT: u8 = 88;
/// SHAPE has 1 (ShapeNotify, never sent).
const SHAPE_EVENT: u8 = 90;
/// ...and first error codes (XInput 5, SYNC 3, XKB 1, RandR 4).
const XINPUT_ERROR: u8 = 129;
const SYNC_ERROR: u8 = 134;
const XKB_ERROR: u8 = 137;
const RANDR_ERROR: u8 = 138;
/// GLX has 14.
const GLX_ERROR: u8 = 142;
/// RENDER has 5.
const RENDER_ERROR: u8 = 156;
/// Extensions by name: major opcode, first event, first error.
const EXTENSIONS: &[(&[u8], u8, u8, u8)] = &[
    (b"BIG-REQUESTS", BIG_REQUESTS, 0, 0),
    (b"XKEYBOARD", XKB, XKB_EVENT, XKB_ERROR),
    (b"XInputExtension", XINPUT, XINPUT_EVENT, XINPUT_ERROR),
    (b"SYNC", SYNC, SYNC_EVENT, SYNC_ERROR),
    (b"Present", PRESENT, 0, 0),
    (b"Generic Event Extension", XGE, 0, 0),
    (b"RANDR", RANDR, RANDR_EVENT, RANDR_ERROR),
    (b"GLX", GLX, GLX_EVENT, GLX_ERROR),
    (b"SHAPE", SHAPE, SHAPE_EVENT, 0),
    (b"RENDER", RENDER, 0, RENDER_ERROR),
];

/// The extensions clients are told of. `PAWX_RENDER=0` leaves
/// RENDER out.
fn extensions() -> impl Iterator<Item = &'static (&'static [u8], u8, u8, u8)> {
    static RENDERS: OnceLock<bool> = OnceLock::new();
    let renders = *RENDERS.get_or_init(|| std::env::var("PAWX_RENDER").map_or(true, |v| v != "0"));
    EXTENSIONS.iter().filter(move |e| e.1 != RENDER || renders)
}
/// Requests up to 16 MiB with BIG-REQUESTS.
const BIG_REQUEST_UNITS: u32 = 4 << 20;
/// Native windows get ids from here on.
const FIRST_NATIVE: u32 = 0x1000;
const CLIENT_ID_MASK: u32 = 0x001f_ffff;

// Error codes.
const BAD_VALUE: u8 = 2;
const BAD_WINDOW: u8 = 3;
const BAD_ATOM: u8 = 5;
const BAD_FONT: u8 = 7;
const BAD_MATCH: u8 = 8;
const BAD_NAME: u8 = 15;
const BAD_DRAWABLE: u8 = 9;
const BAD_GC: u8 = 13;
const BAD_LENGTH: u8 = 16;
const BAD_IMPLEMENTATION: u8 = 17;
const BAD_ACCESS: u8 = 10;

// Predefined atoms used here.
const ATOM_ATOM: u32 = 4;
const ATOM_CARDINAL: u32 = 6;
const ATOM_STRING: u32 = 31;
const ATOM_WINDOW: u32 = 33;
const ATOM_WM_HINTS: u32 = 35;

// Event masks.
const KEY_PRESS_MASK: u32 = 0x1;
const KEY_RELEASE_MASK: u32 = 0x2;
const BUTTON_PRESS_MASK: u32 = 0x4;
const BUTTON_RELEASE_MASK: u32 = 0x8;
const ENTER_WINDOW_MASK: u32 = 0x10;
const LEAVE_WINDOW_MASK: u32 = 0x20;
const POINTER_MOTION_MASK: u32 = 0x40;
/// Button1Motion..Button5Motion, ButtonMotion.
const BUTTON_MOTION_MASKS: u32 = 0x100 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000;
const EXPOSURE_MASK: u32 = 0x8000;
const STRUCTURE_NOTIFY_MASK: u32 = 0x2_0000;
const SUBSTRUCTURE_NOTIFY_MASK: u32 = 0x8_0000;
const FOCUS_CHANGE_MASK: u32 = 0x20_0000;
const PROPERTY_CHANGE_MASK: u32 = 0x40_0000;

// Event codes.
const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const BUTTON_PRESS: u8 = 4;
const BUTTON_RELEASE: u8 = 5;
const MOTION_NOTIFY: u8 = 6;
const ENTER_NOTIFY: u8 = 7;
const LEAVE_NOTIFY: u8 = 8;
const FOCUS_IN: u8 = 9;
const FOCUS_OUT: u8 = 10;
const EXPOSE: u8 = 12;
const NO_EXPOSE: u8 = 14;
const DESTROY_NOTIFY: u8 = 17;
const UNMAP_NOTIFY: u8 = 18;
const MAP_NOTIFY: u8 = 19;
const CONFIGURE_NOTIFY: u8 = 22;
const PROPERTY_NOTIFY: u8 = 28;
const SELECTION_CLEAR: u8 = 29;
const SELECTION_REQUEST: u8 = 30;
const SELECTION_NOTIFY: u8 = 31;
const CLIENT_MESSAGE: u8 = 33;
/// Extensions' events longer than 32 bytes (XInput 2, Present).
const GENERIC_EVENT: u8 = 35;

/// Core requests that have a reply: unknown ones get an error, so the
/// client does not wait forever.
const WITH_REPLY: &[u8] = &[
    3, 14, 15, 16, 17, 20, 21, 23, 26, 31, 38, 39, 40, 43, 44, 47, 48, 49, 50, 52, 73, 83, 84, 85,
    86, 87, 91, 92, 97, 98, 99, 101, 103, 106, 108, 110, 116, 117, 118, 119,
];

/// Draw lists longer than this lose their oldest half (a client that
/// never repaints its whole window).
const MAX_OPS: usize = 20_000;

/// What the host (the GPUI side) is told about X clients' top-level
/// windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostEvent {
    /// Viewable now: show it.
    Mapped(u32),
    Unmapped(u32),
    Destroyed(u32),
    /// Its size changed (by the client).
    Configured(u32),
    /// Something was drawn: repaint (sent once until the next `scene`).
    Damaged(u32),
    Title(u32),
    /// A dockapp came up: show this window (its icon window) as a widget,
    /// not as a window of its own. It goes with `Unmapped` or `Destroyed`
    /// of the window or of its leader.
    DockApp(u32),
    /// Give it the keyboard (it grabbed it, or asked for the focus).
    Focus(u32),
    /// An XEmbed tray icon to show (or redraw). Not a window of its own.
    Tray(u32),
    /// A top-level of the desktop (`_NET_WM_WINDOW_TYPE_DESKTOP`) came up:
    /// the host lays it into its desktop, over the picture and under the
    /// menu bar (`Server::desktop_windows`), not as a window of its own.
    /// It goes with `Unmapped` or `Destroyed`.
    Desktop(u32),
    /// A client asked for a place of the host's (`Server::set_actions`).
    Action(HostAction),
    /// A client waits for its next frame: `Server::frame` when it is drawn.
    Frame(u32),
}

/// Pointer shapes: what X cursors (cursor-font glyphs) become.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Arrow,
    Crosshair,
    Hand,
    IBeam,
    Move,
    ResizeLeftRight,
    ResizeUpDown,
    NotAllowed,
}

impl CursorShape {
    /// The shape of a glyph of the standard cursor font.
    fn of_glyph(glyph: u16) -> CursorShape {
        match glyph {
            30 | 34 | 90 | 130 | 32 | 128 => CursorShape::Crosshair,
            58 | 60 => CursorShape::Hand,
            152 => CursorShape::IBeam,
            52 => CursorShape::Move,
            108 | 70 | 96 => CursorShape::ResizeLeftRight,
            116 | 138 | 16 => CursorShape::ResizeUpDown,
            0 | 24 => CursorShape::NotAllowed,
            _ => CursorShape::Arrow,
        }
    }
}

/// A top-level window, for the host to show.
#[derive(Clone, Debug)]
pub struct TopLevel {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub title: String,
    /// Menus, tooltips, overlays: no frame, placed where asked (root
    /// coordinates, in screen pixels).
    pub override_redirect: bool,
    /// 32-bit: see-through where it draws nothing.
    pub argb: bool,
    /// Its WM_NORMAL_HINTS leave the size free.
    pub resizable: bool,
    /// Its app: WM_CLASS's class (else its instance). The host groups
    /// windows by it (taskbar, dock).
    pub class: Option<String>,
}

/// A window and what is drawn in it, in top-level coordinates.
#[derive(Clone, Debug)]
pub struct Layer {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub background: Option<Pixel>,
    pub ops: Vec<Op>,
    /// Its shape (SHAPE's bounding region, within its parents'), in
    /// top-level coordinates: drawn only there. None: all of it.
    pub shape: Option<Vec<(i32, i32, u32, u32)>>,
}

/// Pointer input from the host, in top-level coordinates.
#[derive(Clone, Copy, Debug)]
pub enum Pointer {
    Move,
    Press(u8),
    Release(u8),
    Leave,
}

/// Modifier state as X has it: Shift 1, Control 4, Mod1 (Alt) 8, Mod4
/// (Super) 0x40; buttons from 0x100.
pub type ModState = u16;

/// A window an X client made.
struct ClientWindow {
    owner: u32,
    parent: u32,
    x: i16,
    y: i16,
    w: u16,
    h: u16,
    border: u16,
    mapped: bool,
    override_redirect: bool,
    /// A popup its client put under another window.
    lowered: bool,
    background: Option<Pixel>,
    argb: bool,
    cursor: Option<u32>,
    /// Event masks by client.
    masks: HashMap<u32, u32>,
    /// XInput 2 event masks (bit n: event type n), per client and per
    /// device as selected (all, all master, one); first mask word only.
    xi_masks: HashMap<u32, HashMap<u16, u64>>,
    /// Stacking among siblings: higher is above.
    order: u64,
    ops: Vec<Op>,
}

impl ClientWindow {
    fn depth(&self) -> u8 {
        if self.argb { 32 } else { 24 }
    }

    /// Its background as the host paints it: white when it has none,
    /// unless it is see-through.
    fn shown_background(&self) -> Option<Pixel> {
        self.background.or((!self.argb).then_some(0xffff_ffff))
    }
}

/// Off-screen pictures: drawn into like windows, shown by CopyArea. The
/// list is shared with the copies made of it (and copied when drawn into
/// after that).
struct Pixmap {
    owner: u32,
    w: u16,
    h: u16,
    depth: u8,
    ops: Arc<Vec<Op>>,
    /// All of it as one picture, once something read it so, until it is
    /// drawn into.
    flat: Option<Arc<Bitmap>>,
    /// A copy of a native window with round corners (`Native::outlines`),
    /// or a copy of that by RENDER: see-through outside them, though its
    /// depth has no alpha. A stage manager's pictures look like the windows.
    outlined: bool,
}

impl Pixmap {
    /// What is where nothing was drawn: black, if it has no alpha.
    fn background(&self) -> Option<Pixel> {
        (self.depth == 24 && !self.outlined).then_some(0xff00_0000)
    }

    /// Its draw list, to draw into.
    fn list(&mut self) -> &mut Vec<Op> {
        self.flat = None;
        Arc::make_mut(&mut self.ops)
    }

    /// What it shows as one picture: what a PutImage left, if that is all
    /// there is, so the host keeps its texture.
    fn flat(&mut self) -> Arc<Bitmap> {
        if let Some(flat) = &self.flat {
            return flat.clone();
        }
        let (w, h) = (self.w as u32, self.h as u32);
        let flat = match &self.ops[..] {
            [Op::Image { x: 0, y: 0, bitmap }]
                if (bitmap.width, bitmap.height) == (w, h)
                    && (self.background().is_none()
                        || bitmap.bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255)) =>
            {
                bitmap.clone()
            }
            ops => {
                let background = self.background();
                Arc::new(Bitmap {
                    id: draw::new_id(),
                    width: w,
                    height: h,
                    bgra: draw::raster(w, h, background, ops),
                })
            }
        };
        self.flat = Some(flat.clone());
        flat
    }
}

/// A graphics context: what primitives take from it.
#[derive(Clone)]
struct Gc {
    owner: u32,
    /// 3 copy (the rest draw as copy), 6 xor.
    function: u8,
    foreground: Pixel,
    background: Pixel,
    line_width: u16,
    /// 0 solid, 1 on-off dash, 2 double dash.
    line_style: u8,
    /// 0 not-last, 1 butt, 2 round, 3 projecting.
    cap_style: u8,
    /// 0 miter, 1 round, 2 bevel.
    join_style: u8,
    dashes: Vec<u8>,
    font: Option<u32>,
    /// 0 chord, 1 pie slice.
    arc_mode: u8,
    exposures: bool,
    clip_origin: (i16, i16),
    /// None: no clipping.
    clip: Option<Vec<(i16, i16, u16, u16)>>,
}

impl Gc {
    fn new(owner: u32) -> Gc {
        Gc {
            owner,
            function: 3,
            foreground: 0,
            background: 0x00ff_ffff,
            line_width: 0,
            line_style: 0,
            cap_style: 1,
            join_style: 0,
            dashes: vec![4],
            font: None,
            arc_mode: 1,
            exposures: true,
            clip_origin: (0, 0),
            clip: None,
        }
    }

    fn pen(&self) -> Pen {
        Pen {
            width: self.line_width.max(1) as f32,
            color: self.foreground,
            cap: match self.cap_style {
                2 => 1,
                3 => 2,
                _ => 0,
            },
            join: self.join_style.min(2),
            dashes: (self.line_style != 0)
                .then(|| self.dashes.iter().map(|&d| d.max(1) as f32).collect()),
        }
    }

    /// The ops through the GC's clip rectangles (their bounding box).
    fn clipped(&self, ops: Vec<Op>) -> Vec<Op> {
        let Some(rects) = &self.clip else {
            return ops;
        };
        let (ox, oy) = (self.clip_origin.0 as i32, self.clip_origin.1 as i32);
        let mut bounds: Option<(i32, i32, i32, i32)> = None;
        for &(x, y, w, h) in rects {
            let (x0, y0) = (x as i32 + ox, y as i32 + oy);
            let (x1, y1) = (x0 + w as i32, y0 + h as i32);
            bounds = Some(match bounds {
                None => (x0, y0, x1, y1),
                Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
            });
        }
        match bounds {
            Some((x0, y0, x1, y1)) if !ops.is_empty() => vec![Op::Clipped {
                clip: (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32),
                ops,
            }],
            _ => Vec::new(),
        }
    }
}

/// A one-bit image (bits LSB first, rows of `stride` bytes, `left` bits
/// skipped at each row's start) as BGRA pixels: `one` and `zero` (ARGB).
fn expand_bits(
    data: &[u8],
    w: usize,
    h: usize,
    left: usize,
    stride: usize,
    one: Pixel,
    zero: Pixel,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let bit = left + x;
            let set = data
                .get(y * stride + bit / 8)
                .is_some_and(|b| b >> (bit % 8) & 1 != 0);
            out.extend_from_slice(&(if set { one } else { zero }).to_le_bytes());
        }
    }
    out
}

/// An X pixel as a colour: opaque for 24-bit drawables; for 32-bit ones
/// the alpha is the top byte (premultiplied, as compositors read it), and
/// 8-bit ones have nothing else.
fn x_color(pixel: u32, depth: u8) -> Pixel {
    match depth {
        32 => {}
        8 => return pixel << 24,
        _ => return 0xff00_0000 | (pixel & 0x00ff_ffff),
    }
    let a = pixel >> 24;
    if a == 0 {
        return 0;
    }
    let straight = |shift: u32| (((pixel >> shift) & 0xff) * 255 / a).min(255) << shift;
    (a << 24) | straight(16) | straight(8) | straight(0)
}

/// The colours of what is drawn, for a drawable of some depth.
fn set_colors(op: &mut Op, depth: u8) {
    match op {
        Op::Fill { color, .. } | Op::Polygon { color, .. } => *color = x_color(*color, depth),
        Op::Stroke { pen, .. } => pen.color = x_color(pen.color, depth),
        Op::Text {
            color, background, ..
        } => {
            *color = x_color(*color, depth);
            if let Some((bg, ..)) = background {
                *bg = x_color(*bg, depth);
            }
        }
        Op::Clipped { ops, .. } => ops.iter_mut().for_each(|o| set_colors(o, depth)),
        Op::Xor(op) => set_colors(op, depth),
        Op::Image { .. } | Op::Picture { .. } | Op::Copy { .. } => {}
    }
}

/// A property value: type, format (8, 16, 32), bytes.
type Property = (u32, u8, Vec<u8>);

#[derive(Default)]
struct State {
    atoms: Atoms,
    /// Native window <-> X id; ids are never reused.
    native_to_x: HashMap<u64, u32>,
    x_to_native: HashMap<u32, u64>,
    next_native: u32,
    windows: HashMap<u32, ClientWindow>,
    next_order: u64,
    root_masks: HashMap<u32, u32>,
    properties: HashMap<(u32, u32), Property>,
    gcs: HashMap<u32, Gc>,
    pixmaps: HashMap<u32, Pixmap>,
    /// Fonts: owner, spec, whether it is the cursor font.
    fonts: HashMap<u32, (u32, FontSpec, bool)>,
    cursors: HashMap<u32, CursorShape>,
    /// Cursors made from the cursor font while it is open: (font, the
    /// character given). x11rb gives the shape's index, not its glyph
    /// (half of it), and closes the font at once; Xlib keeps it open.
    glyph_cursors: HashMap<u32, (u32, u16)>,
    /// Selection atom -> (owner window, owner client).
    selections: HashMap<u32, (u32, u32)>,
    /// What the XSETTINGS and RESOURCE_MANAGER say now, and the serial of
    /// the former.
    look: Option<Look>,
    xsettings_serial: u32,
    metrics: HashMap<FontSpec, Arc<FontMetrics>>,
    /// Where the host put each top-level (root coordinates).
    positions: HashMap<u32, (i32, i32)>,
    /// Pointer: the window under it and the implicit grab of a press.
    hovered: Option<u32>,
    grab: Option<(u32, u32)>,
    buttons: ModState,
    /// GrabPointer: window, client, event mask, cursor.
    pointer_grab: Option<(u32, u32, u32, Option<CursorShape>)>,
    /// GrabKeyboard: window, client.
    keyboard_grab: Option<(u32, u32)>,
    /// That grab is XIGrabDevice's: event mask, owner events. None: a core
    /// one.
    xi_key_grab: Option<(u64, bool)>,
    /// Passive grabs (GrabKey, GrabButton), and the key or buttons whose
    /// press made one active: the grab ends when they are let go.
    key_grabs: Vec<grabs::KeyGrab>,
    button_grabs: Vec<grabs::ButtonGrab>,
    passive_key: Option<(u8, u32, u32)>,
    passive_pointer: Option<(u32, u32)>,
    /// The client window with the input focus, and the top-level the host
    /// has active.
    focus: Option<u32>,
    /// The focus window was told FocusOut (its host window went inactive)
    /// and is told FocusIn when it is active again.
    focus_suspended: bool,
    /// GLX contexts (the clients render): their clients.
    glx_contexts: HashMap<u32, u32>,
    /// XInput 2 selections on the root: by client, by device.
    root_xi: HashMap<u32, HashMap<u16, u64>>,
    /// Passive grabs of swipes on the touchpad, and the swipe going on.
    swipes: gestures::Swipes,
    /// Where the pointer was last told to root listeners.
    root_pointer: Option<(i32, i32)>,
    active: Option<u32>,
    /// The pointer's shape on each top-level.
    shapes: HashMap<u32, CursorShape>,
    /// Our own windows by top-level: the host's handles.
    handles: HashMap<u32, u64>,
    /// The keyboard group (0: US, 1: Russian) and the modifiers clients
    /// last heard of.
    group: u8,
    mods: ModState,
    /// Clients using XKB, with the XKB events they selected.
    xkb_events: HashMap<u32, u16>,
    /// A press delivered as XInput 2: the window and client that get the
    /// pointer until the buttons are up.
    xi_grab: Option<(u32, u32)>,
    /// XIGrabDevice of the pointer (menus): window, client, event mask,
    /// owner events. Ends with XIUngrabDevice or when the window goes.
    xi_device_grab: Option<(u32, u32, u64, bool)>,
    /// SYNC: counters (owner, value) and fences (owner, triggered).
    counters: HashMap<u32, (u32, i64)>,
    fences: HashMap<u32, (u32, bool)>,
    /// Present: event id -> (window, client, event mask).
    present: HashMap<u32, (u32, u32, u32)>,
    /// Dockapps: the window shown -> its leader.
    dockapps: HashMap<u32, u32>,
    /// XEmbed tray icons: the window, and whether it is shown
    /// (XEMBED_MAPPED). Embedded into the tray, not a top-level.
    tray: HashMap<u32, bool>,
    /// SHAPE regions set by clients: by window and kind (bounding, clip,
    /// input). A window without one has the whole of itself.
    regions: HashMap<(u32, u8), Vec<ShapeRect>>,
    /// Present: the frames waited for.
    frames: present::Frames,
    /// RENDER: pictures and glyph sets.
    render: render::Render,
}

impl State {
    fn x_id(&mut self, native: u64) -> u32 {
        if let Some(&id) = self.native_to_x.get(&native) {
            return id;
        }
        let id = FIRST_NATIVE + self.next_native;
        self.next_native += 1;
        self.native_to_x.insert(native, id);
        self.x_to_native.insert(id, native);
        id
    }

    /// The id of one of the platform's windows: the client's own, where it
    /// shows a client's top-level. None for the shell's.
    fn listed_id(&mut self, w: &NativeWindow) -> Option<u32> {
        let shown = self.handles.iter().find(|&(_, &h)| h == w.id);
        match shown {
            Some((&top, _)) => Some(top),
            None => (!w.own).then(|| self.x_id(w.id)),
        }
    }

    fn toplevel(&self, mut id: u32) -> Option<u32> {
        for _ in 0..64 {
            let w = self.windows.get(&id)?;
            if w.parent == ROOT {
                return Some(id);
            }
            id = w.parent;
        }
        None
    }

    /// Mapped, and every ancestor too.
    fn viewable(&self, mut id: u32) -> bool {
        for _ in 0..64 {
            let Some(w) = self.windows.get(&id) else {
                return false;
            };
            if !w.mapped {
                return false;
            }
            // A tray icon's parent is the manager window, which is not
            // mapped: the icon is shown by the host, not on the root.
            if self.tray.contains_key(&id) || w.parent == ROOT {
                return true;
            }
            id = w.parent;
        }
        false
    }

    /// Origin of a window inside its top-level.
    fn offset(&self, mut id: u32) -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        for _ in 0..64 {
            let Some(w) = self.windows.get(&id) else {
                break;
            };
            if w.parent == ROOT {
                break;
            }
            x += w.x as i32 + w.border as i32;
            y += w.y as i32 + w.border as i32;
            id = w.parent;
        }
        (x, y)
    }

    /// Children bottom to top.
    fn children(&self, parent: u32) -> Vec<u32> {
        let mut children: Vec<(u64, u32)> = self
            .windows
            .iter()
            .filter(|(_, w)| w.parent == parent)
            .map(|(&id, w)| (w.order, id))
            .collect();
        children.sort_unstable();
        children.into_iter().map(|(_, id)| id).collect()
    }

    /// The path from a top-level down to the deepest mapped window at a
    /// point of it.
    fn path_at(&self, top: u32, x: i32, y: i32) -> Vec<u32> {
        let mut path = vec![top];
        let mut current = top;
        'down: loop {
            for child in self.children(current).into_iter().rev() {
                let w = &self.windows[&child];
                if !w.mapped {
                    continue;
                }
                let (ox, oy) = self.offset(child);
                if x >= ox && y >= oy && x < ox + w.w as i32 && y < oy + w.h as i32 {
                    path.push(child);
                    current = child;
                    continue 'down;
                }
            }
            return path;
        }
    }

    /// Whether `name` is among a window's `_NET_WM_WINDOW_TYPE`.
    fn has_window_type(&self, id: u32, name: &str) -> bool {
        self.lists(id, "_NET_WM_WINDOW_TYPE", name)
    }

    /// Whether the atom `name` is in a property of a window.
    fn lists(&self, id: u32, property: &str, name: &str) -> bool {
        let find = |name| self.atoms.find(name);
        let (Some(property), Some(kind)) = (find(property), find(name)) else {
            return false;
        };
        self.properties
            .get(&(id, property))
            .is_some_and(|(_, _, data)| paw_x11::dockapp::words(data).contains(&kind))
    }

    fn property_text(&self, window: u32, name: &str) -> Option<String> {
        let atom = self.atoms.find(name)?;
        let (_, _, data) = self.properties.get(&(window, atom))?;
        Some(String::from_utf8_lossy(data).into_owned())
    }

    /// Where a client window's origin is on the root.
    fn root_origin(&self, id: u32) -> Option<(i32, i32)> {
        let top = self.toplevel(id)?;
        let (tx, ty) = self.positions.get(&top).copied().unwrap_or_else(|| {
            let w = &self.windows[&top];
            (w.x as i32, w.y as i32)
        });
        let (ox, oy) = self.offset(id);
        Some((tx + ox, ty + oy))
    }

    /// The topmost mapped override-redirect top-level accepting input
    /// at a root position, with its origin.
    fn popup_at(&self, root: (i32, i32)) -> Option<(u32, i32, i32)> {
        self.children(ROOT).into_iter().rev().find_map(|id| {
            let w = self.windows.get(&id)?;
            if !w.mapped || !w.override_redirect || dockapp::is_dockapp_window(self, id) {
                return None;
            }
            let (x, y) = self.root_origin(id)?;
            let inside =
                root.0 >= x && root.1 >= y && root.0 < x + w.w as i32 && root.1 < y + w.h as i32;
            if !inside {
                return None;
            }
            // A transparent animation overlay can cover every card.
            let input = shape::input(self, id)?;
            shape::contains(&input, root.0 - x, root.1 - y).then_some((id, x, y))
        })
    }

    /// The largest mapped window inside `id` that a client takes keys on:
    /// `mask` in the core protocol, `event` in XInput 2.
    fn key_window(&self, id: u32, mask: u32, event: u16) -> Option<u32> {
        let mut best: Option<(u32, u32)> = None;
        let mut stack = self.children(id);
        while let Some(child) = stack.pop() {
            let Some(w) = self.windows.get(&child) else {
                continue;
            };
            if !w.mapped {
                continue;
            }
            if w.masks.values().any(|m| m & mask != 0)
                || xinput::keyboard_clients(w, event).next().is_some()
            {
                let area = w.w as u32 * w.h as u32;
                if best.is_none_or(|(a, _)| area > a) {
                    best = Some((area, child));
                }
            }
            stack.extend(self.children(child));
        }
        best.map(|(_, id)| id)
    }

    /// The windows from below `ancestor` down to `id`, top first.
    fn path_between(&self, ancestor: u32, mut id: u32) -> Vec<u32> {
        let mut path = Vec::new();
        for _ in 0..64 {
            if id == ancestor {
                break;
            }
            path.insert(0, id);
            match self.windows.get(&id) {
                Some(w) => id = w.parent,
                None => break,
            }
        }
        path
    }

    /// Whether `id` is `ancestor` or inside it.
    fn inside(&self, mut id: u32, ancestor: u32) -> bool {
        for _ in 0..64 {
            if id == ancestor {
                return true;
            }
            match self.windows.get(&id) {
                Some(w) => id = w.parent,
                None => return false,
            }
        }
        false
    }

    /// The pointer's shape over a window: its cursor or its nearest
    /// ancestor's.
    fn cursor_at(&self, mut id: u32) -> CursorShape {
        if let Some((.., Some(shape))) = self.pointer_grab {
            return shape;
        }
        for _ in 0..64 {
            let Some(w) = self.windows.get(&id) else {
                break;
            };
            if let Some(shape) = w.cursor.and_then(|c| self.cursors.get(&c)) {
                return *shape;
            }
            id = w.parent;
        }
        CursorShape::Arrow
    }

    /// After the pointer or cursors changed: the top-level whose shape is
    /// now different.
    fn update_cursor(&mut self) -> Option<u32> {
        let hovered = self.hovered?;
        let top = self.toplevel(hovered)?;
        let shape = self.cursor_at(hovered);
        (self.shapes.insert(top, shape) != Some(shape)).then_some(top)
    }

    /// WM_CLASS's class, else its instance.
    fn wm_class(&self, id: u32) -> Option<String> {
        let data = &self.properties.get(&(id, self.atoms.find("WM_CLASS")?))?.2;
        let mut parts = data
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned());
        let instance = parts.next();
        parts.next().or(instance)
    }

    fn mask_of(&self, window: u32, client: u32) -> u32 {
        self.windows
            .get(&window)
            .and_then(|w| w.masks.get(&client))
            .copied()
            .unwrap_or(0)
    }
}

/// A client's connection: where its replies and events go.
struct Conn {
    writer: Mutex<Box<dyn Write + Send>>,
    /// Sequence number of the request being (or last) handled.
    seq: AtomicU32,
    /// BIG-REQUESTS enabled: a zero length is followed by a 32-bit one.
    big: AtomicBool,
    close: Box<dyn Fn() + Send + Sync>,
    /// Cut off by the host or KillClient: what else it sends is not read.
    cut: AtomicBool,
}

pub(crate) struct Shared {
    native: Arc<dyn Native>,
    /// The platform says where our windows are (see `watch_places`).
    places_told: AtomicBool,
    state: Mutex<State>,
    conns: Mutex<HashMap<u32, Arc<Conn>>>,
    host: Mutex<Option<async_channel::Sender<HostEvent>>>,
    damaged: Mutex<HashSet<u32>>,
    fonts: OnceLock<Arc<dyn Fonts>>,
    bitmaps: AtomicU64,
    started: Instant,
    cookie: [u8; auth::COOKIE_LEN],
    /// The host's appearance (light or dark, accent, contrast), when the
    /// host tells it: over what the platform's look says.
    appearance: Mutex<Option<paw_core::Appearance>>,
}

/// Events to send once the state lock is let go: (client, event).
type Outbox = Vec<(u32, Vec<u8>)>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    pub(crate) fn new(native: Arc<dyn Native>, cookie: [u8; auth::COOKIE_LEN]) -> Shared {
        Shared {
            native,
            places_told: AtomicBool::new(false),
            state: Mutex::new(State::default()),
            conns: Mutex::new(HashMap::new()),
            host: Mutex::new(None),
            damaged: Mutex::new(HashSet::new()),
            fonts: OnceLock::new(),
            appearance: Mutex::new(None),
            bitmaps: AtomicU64::new(1),
            started: Instant::now(),
            cookie,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn host(&self, event: HostEvent) {
        if let Some(tx) = &*lock(&self.host) {
            let _ = tx.try_send(event);
        }
    }

    fn damage(&self, top: u32) {
        if lock(&self.damaged).insert(top) {
            self.host(HostEvent::Damaged(top));
        }
    }

    /// The pointer anywhere on the screen (over other apps too), for
    /// clients that follow it from the root with XInput 2 raw motion
    /// (xeyes). Called a few dozen times a second.
    pub(crate) fn poll_pointer(&self) {
        present::hidden(self);
        let (px, py) = self.native.pointer();
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            let clients = xinput::raw_listeners(&state);
            if clients.is_empty() {
                state.root_pointer = None;
                return;
            }
            let at = (px, py);
            let Some(old) = state.root_pointer.replace(at).filter(|old| *old != at) else {
                return;
            };
            let e = xinput::raw_motion(self.time(), (px - old.0, py - old.1));
            for client in clients {
                out.push((client, e.clone()));
            }
        }
        self.send(out);
    }

    pub(crate) fn frame(&self, top: u32) {
        present::frame(self, top);
    }

    fn send(&self, events: Outbox) {
        for (client, mut event) in events {
            let conn = lock(&self.conns).get(&client).cloned();
            if let Some(conn) = conn {
                // The number is read once nothing else can be written: one
                // older than that of a reply already sent would be taken
                // for a round of 65536 more, and the client would wait for
                // its next reply forever.
                let mut writer = lock(&conn.writer);
                let seq = conn.seq.load(Ordering::Relaxed) as u16;
                event[2..4].copy_from_slice(&seq.to_le_bytes());
                let _ = writer.write_all(&event);
            }
        }
    }

    fn metrics(&self, state: &mut State, font: FontSpec) -> Arc<FontMetrics> {
        if let Some(m) = state.metrics.get(&font) {
            return m.clone();
        }
        let Some(fonts) = self.fonts.get() else {
            // Not kept: the host's measures come later.
            return Arc::new(draw::rough_metrics(&font));
        };
        let metrics = Arc::new(fonts.metrics(&font));
        state.metrics.insert(font, metrics.clone());
        metrics
    }

    pub(crate) fn native_watch(&self, changed: Box<dyn Fn() + Send + Sync>) {
        self.native.watch_look(changed);
    }

    pub(crate) fn watch_desktops(&self, changed: Box<dyn Fn() + Send + Sync>) {
        self.native.watch_desktops(changed);
    }

    /// An X client that has the CLIPBOARD loses it when the host's is taken.
    pub(crate) fn watch_clipboard(self: &Arc<Self>) {
        let shared = Arc::downgrade(self);
        self.native.watch_clipboard(Box::new(move || {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let time = shared.time();
            let mut out = Outbox::new();
            {
                let mut state = shared.state();
                let selection = state.atoms.intern("CLIPBOARD");
                if let Some((owner, client)) = state.selections.remove(&selection) {
                    let mut e = Out::default();
                    e.u8(SELECTION_CLEAR)
                        .u8(0)
                        .u16(0)
                        .u32(time)
                        .u32(owner)
                        .u32(selection)
                        .zeros(16);
                    out.push((client, e.0));
                }
            }
            shared.send(out);
        }));
    }

    /// Swipes on the touchpad, and what the platform gives them.
    pub(crate) fn watch_swipes(self: &Arc<Self>) {
        let (swiped, changed) = (Arc::downgrade(self), Arc::downgrade(self));
        self.native.watch_swipes(
            Box::new(move |swipe| {
                if let Some(shared) = swiped.upgrade() {
                    gestures::swiped(&shared, swipe);
                }
            }),
            Box::new(move || {
                if let Some(shared) = changed.upgrade() {
                    gestures::changed(&shared);
                }
            }),
        );
    }

    /// Top-levels' places, where the platform tells them, not the windows.
    pub(crate) fn watch_places(self: &Arc<Self>) {
        let shared = Arc::downgrade(self);
        let moved = move |handle, x, y| {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let top = {
                let state = shared.state();
                let it = |(_, known): &(&u32, &u64)| **known == handle;
                state.handles.iter().find(it).map(|(top, _)| *top)
            };
            if let Some(top) = top {
                shared.moved(top, x, y);
            }
        };
        if self.native.watch_places(Box::new(moved)) {
            self.places_told.store(true, Ordering::Relaxed);
        }
    }

    /// A window of the host's says it is there.
    pub(crate) fn host_moved(&self, top: u32, x: i32, y: i32) {
        if !self.places_told.load(Ordering::Relaxed) {
            self.moved(top, x, y);
        }
    }

    /// The host's appearance, over the platform's look from now on.
    pub(crate) fn set_appearance(&self, appearance: paw_core::Appearance) {
        *lock(&self.appearance) = Some(appearance);
        self.refresh_look();
    }

    /// Reads the host's look; when it differs from what clients were
    /// told, publishes it: `_XSETTINGS_SETTINGS` on our manager window
    /// (serial up, PropertyNotify to those watching it) and the root's
    /// RESOURCE_MANAGER.
    pub(crate) fn refresh_look(&self) {
        // Everything said: clients of this server have no other source.
        let mut look = self.native.look();
        if let Some(appearance) = *lock(&self.appearance) {
            look.appearance = appearance;
        }
        let look = look.or_defaults();
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            if state.look.as_ref() == Some(&look) {
                return;
            }
            let first = state.look.replace(look.clone()).is_none();
            let time = self.time();
            let selection = state.atoms.intern("_XSETTINGS_S0");
            let settings = state.atoms.intern("_XSETTINGS_SETTINGS");
            if first {
                state.windows.insert(SERVER_WINDOW, manager_window());
                state.selections.insert(selection, (SERVER_WINDOW, 0));
                tray::claim(&mut state);
            } else {
                state.xsettings_serial += 1;
            }
            // Another manager (xsettingsd) took the selection: its to tell.
            if state.selections.get(&selection) == Some(&(SERVER_WINDOW, 0)) {
                let data = xsettings::encode(&look, state.xsettings_serial);
                state
                    .properties
                    .insert((SERVER_WINDOW, settings), (settings, 8, data));
                property_notify(&state, SERVER_WINDOW, settings, 0, time, &mut out);
            }
            let resources = state.atoms.intern("RESOURCE_MANAGER");
            if !first && !state.properties.contains_key(&(ROOT, resources)) {
                property_notify(&state, ROOT, resources, 0, time, &mut out);
            }
        }
        self.send(out);
    }

    pub(crate) fn set_fonts(&self, fonts: Arc<dyn Fonts>) {
        let _ = self.fonts.set(fonts);
    }

    pub(crate) fn host_events(&self) -> async_channel::Receiver<HostEvent> {
        let (tx, rx) = async_channel::unbounded();
        *lock(&self.host) = Some(tx);
        // Windows already up.
        let (mapped, trays) = {
            let state = self.state();
            let mapped: Vec<HostEvent> = state
                .windows
                .iter()
                .filter(|(_, w)| w.parent == ROOT && w.mapped)
                .map(|(&id, _)| id)
                .filter(|id| !state.dockapps.values().any(|l| l == id))
                .map(|id| {
                    if state.dockapps.contains_key(&id) {
                        HostEvent::DockApp(id)
                    } else if desktop::is_desktop(&state, id) {
                        HostEvent::Desktop(id)
                    } else {
                        HostEvent::Mapped(id)
                    }
                })
                .collect();
            let trays: Vec<u32> = state
                .tray
                .iter()
                .filter(|(_, shown)| **shown)
                .map(|(id, _)| *id)
                .collect();
            (mapped, trays)
        };
        for event in mapped {
            self.host(event);
        }
        for id in trays {
            self.host(HostEvent::Tray(id));
        }
        rx
    }

    pub(crate) fn tray_app(&self, id: u32) -> Option<TrayApp> {
        tray::describe(&self.state(), id)
    }

    pub(crate) fn tray_image(&self, id: u32) -> Option<(u32, u32, Vec<u8>)> {
        let _ = self.tray_app(id)?;
        let layer = self.scene(id).into_iter().next()?;
        let bgra = draw::raster(layer.width, layer.height, layer.background, &layer.ops);
        Some((layer.width, layer.height, bgra))
    }

    /// What a top-level shows in the rectangle `area` (x, y, width,
    /// height in its own coordinates), as straight BGRA, see-through where
    /// nothing is drawn. Fills, polygons and images (`draw::raster`).
    pub(crate) fn picture(&self, id: u32, area: (i32, i32, u32, u32)) -> Option<Vec<u8>> {
        let layers = self.scene(id);
        if layers.is_empty() {
            return None;
        }
        let (x, y, w, h) = area;
        let mut buf = vec![0u8; w as usize * h as usize * 4];
        for l in &layers {
            draw::raster_into(
                &mut buf,
                w,
                h,
                (l.x - x, l.y - y),
                (l.width, l.height),
                l.background,
                &l.ops,
            );
        }
        Some(buf)
    }

    /// The mapped desktop windows (`HostEvent::Desktop`), bottom to top.
    pub(crate) fn desktop_windows(&self) -> Vec<u32> {
        desktop::stacked(&self.state())
    }

    /// Where a window takes the pointer (its SHAPE input region), relative
    /// to the window. None when there is no such window.
    pub(crate) fn input_region(&self, id: u32) -> Option<Vec<ShapeRect>> {
        shape::input(&self.state(), id)
    }

    pub(crate) fn toplevel(&self, id: u32) -> Option<TopLevel> {
        let state = self.state();
        let w = state.windows.get(&id)?;
        let title = state
            .property_text(id, "_NET_WM_NAME")
            .or_else(|| state.property_text(id, "WM_NAME"))
            .unwrap_or_default();
        // WM_NORMAL_HINTS: flags, then min size at [5], max at [7].
        let hints = state
            .atoms
            .find("WM_NORMAL_HINTS")
            .and_then(|a| state.properties.get(&(id, a)))
            .map(|(_, _, data)| {
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| u32::from_le_bytes(*b))
                    .collect::<Vec<u32>>()
            })
            .unwrap_or_default();
        let fixed = hints.len() >= 9
            && hints[0] & 0x30 == 0x30
            && (hints[5], hints[6]) == (hints[7], hints[8]);
        Some(TopLevel {
            x: w.x as i32,
            y: w.y as i32,
            width: w.w as u32,
            height: w.h as u32,
            title,
            override_redirect: w.override_redirect,
            argb: w.argb,
            resizable: !fixed,
            class: state.wm_class(id),
        })
    }

    /// A dockapp the host shows (by the window shown).
    pub(crate) fn dockapp(&self, icon: u32) -> Option<dockapp::DockApp> {
        dockapp::describe(&self.state(), icon)
    }

    /// Cuts off the client that owns a window: Xlib clients end on it.
    /// False when there is no such window.
    pub(crate) fn kill_client(&self, window: u32) -> bool {
        let owner = self.state().windows.get(&window).map(|w| w.owner);
        let Some(owner) = owner else {
            return false;
        };
        self.cut_off(owner);
        true
    }

    /// Cuts a client off: its connection is closed, and its windows go at
    /// once (on Windows closing does not wake the thread reading from it;
    /// the client hears of it when it reads, and ends).
    fn cut_off(&self, client: u32) {
        let conn = lock(&self.conns).get(&client).cloned();
        if let Some(conn) = conn {
            conn.cut.store(true, Ordering::Relaxed);
            (conn.close)();
            disconnect(self, client);
        }
    }

    /// The pointer's shape over a top-level.
    pub(crate) fn cursor(&self, top: u32) -> CursorShape {
        self.state().shapes.get(&top).copied().unwrap_or_default()
    }

    /// Where the host window showing a top-level takes the pointer: its
    /// SHAPE regions, told to the platform (the drawing is GPUI's, clipped
    /// in `ui::paint`). Called when they change and when the window opens.
    pub(crate) fn apply_shape(&self, top: u32) {
        let (handle, bounding, input) = {
            let state = self.state();
            let Some(&handle) = state.handles.get(&top) else {
                return;
            };
            let rects = |rects: &[ShapeRect]| -> Vec<Rect> {
                rects
                    .iter()
                    .map(|&(x, y, w, h)| Rect {
                        x: x as i32,
                        y: y as i32,
                        w: w as u32,
                        h: h as u32,
                    })
                    .collect()
            };
            let set = |kind| state.regions.contains_key(&(top, kind));
            let bounding = state.regions.get(&(top, shape::BOUNDING)).map(|r| rects(r));
            let input = (set(shape::BOUNDING) || set(shape::INPUT))
                .then(|| shape::input(&state, top).map(|r| rects(&r)))
                .flatten();
            (handle, bounding, input)
        };
        self.native
            .shape_own(handle, bounding.as_deref(), input.as_deref());
    }

    /// The host's handle of the window showing a top-level.
    pub(crate) fn set_handle(&self, top: u32, handle: u64) {
        let popup = {
            let mut state = self.state();
            state.handles.insert(top, handle);
            state
                .windows
                .get(&top)
                .filter(|w| w.override_redirect)
                .map(|w| {
                    let dock = state.has_window_type(top, "_NET_WM_WINDOW_TYPE_DOCK");
                    let below = state.lists(top, "_NET_WM_STATE", "_NET_WM_STATE_BELOW");
                    let area = (w.x as i32, w.y as i32, w.w as u32, w.h as u32);
                    (area, dock, below)
                })
        };
        self.apply_icon(top);
        self.apply_class(top);
        self.apply_shape(top);
        // It may have been placed before we knew it.
        if self.places_told.load(Ordering::Relaxed)
            && popup.is_none()
            && let Some(window) = self.native.window(handle)
        {
            self.moved(top, window.rect.x, window.rect.y);
        }
        if let Some(((x, y, w, h), dock, below)) = popup {
            let screen = self.native.screen();
            self.native.own_popup(
                handle,
                Rect {
                    x: x + screen.x,
                    y: y + screen.y,
                    w,
                    h,
                },
                dock,
            );
            // Popups come over everything: this one asked not to.
            if below {
                self.native.put_under_docks(handle);
            }
            let grabbed = {
                let state = self.state();
                let window = state.keyboard_grab.map(|(window, _)| window);
                window.and_then(|w| state.toplevel(w)) == Some(top)
            };
            if grabbed {
                self.focus_popup(top, true);
            }
        }
    }

    /// Gives a frameless window the keyboard, or takes it back.
    fn focus_popup(&self, top: u32, on: bool) {
        let handle = {
            let state = self.state();
            let popup = (state.windows.get(&top)).is_some_and(|w| w.override_redirect);
            state.handles.get(&top).copied().filter(|_| popup)
        };
        if let Some(handle) = handle {
            self.native.focus_own(handle, on);
        }
    }

    /// A top-level's WM_CLASS (its class, else its instance), to the
    /// window showing it: the shell lists it as that app.
    fn apply_class(&self, top: u32) {
        let found = {
            let state = self.state();
            // Menus and overlays (override-redirect) are no app's windows.
            let handle = state.handles.get(&top).copied().filter(|_| {
                state
                    .windows
                    .get(&top)
                    .is_some_and(|w| !w.override_redirect)
            });
            handle.zip(state.wm_class(top))
        };
        if let Some((handle, class)) = found {
            self.native.mark_own(handle, &class);
        }
    }

    pub(crate) fn window_icon(&self, id: u32) -> Option<(u32, u32, Vec<u32>)> {
        let state = self.state();
        let atom = state.atoms.find("_NET_WM_ICON")?;
        let (_, _, data) = state.properties.get(&(id, atom))?;
        icons(data).into_iter().next()
    }

    /// A top-level's _NET_WM_ICON, to the window showing it.
    fn apply_icon(&self, top: u32) {
        let found = {
            let state = self.state();
            let handle = state.handles.get(&top).copied();
            let icon = state
                .atoms
                .find("_NET_WM_ICON")
                .and_then(|a| state.properties.get(&(top, a)))
                .map(|(_, _, data)| icons(data));
            handle.zip(icon)
        };
        if let Some((handle, icons)) = found
            && !icons.is_empty()
        {
            self.native.set_own_icon(handle, &icons);
        }
    }

    /// The host made a top-level active (or not): the focus follows, as a
    /// window manager's would.
    pub(crate) fn activated(&self, top: u32, active: bool) {
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            // Override-redirect windows (menus) take no focus; whatever
            // activated their host window, the focus stays.
            if state.windows.get(&top).is_none_or(|w| w.override_redirect) {
                return;
            }
            if active {
                state.active = Some(top);
                let keep = state.focus.is_some_and(|f| state.inside(f, top));
                if !keep {
                    set_focus(&mut state, Some(top), &mut out);
                } else if std::mem::take(&mut state.focus_suspended)
                    && let Some(f) = state.focus
                {
                    // Told FocusOut when its window went inactive: now in.
                    tell_focus(&state, f, true, &mut out);
                }
            } else if state.active == Some(top) {
                state.active = None;
                // Only the focus in this window loses it: a client may have
                // moved it to its other window already (Chrome does, and
                // took the FocusOut as its new window's).
                if let Some(f) = state.focus.filter(|&f| state.inside(f, top))
                    && !state.focus_suspended
                {
                    state.focus_suspended = true;
                    tell_focus(&state, f, false, &mut out);
                }
            }
        }
        self.send(out);
    }

    /// The top-level and its mapped descendants, bottom to top.
    pub(crate) fn scene(&self, top: u32) -> Vec<Layer> {
        lock(&self.damaged).remove(&top);
        let state = self.state();
        let mut layers = Vec::new();
        // Each window with the shape its parents leave it.
        let mut stack = vec![(top, None)];
        while let Some((id, inherited)) = stack.pop() {
            let Some(w) = state.windows.get(&id) else {
                continue;
            };
            if !w.mapped {
                continue;
            }
            let (x, y) = state.offset(id);
            let shape = shape::within(&state, id, (x, y), inherited);
            layers.push(Layer {
                x,
                y,
                width: w.w as u32,
                height: w.h as u32,
                background: w.background,
                ops: w.ops.clone(),
                shape: shape.as_ref().map(|rects| shape::areas(rects)),
            });
            // Popped last-in first: the bottom child is painted first.
            stack.extend(
                state
                    .children(id)
                    .into_iter()
                    .rev()
                    .map(|child| (child, shape.clone())),
            );
        }
        layers
    }

    /// The host moved a top-level (root coordinates).
    /// The host moved a top-level: the window moved, so a ConfigureNotify
    /// (a real one: there is no frame window between it and the root).
    /// Chrome places its menus by where it thinks its window is, and its
    /// geometry cache takes no synthetic ones: not told, it put them where
    /// its window had been.
    pub(crate) fn moved(&self, top: u32, x: i32, y: i32) {
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            if !state.windows.contains_key(&top) {
                return;
            }
            if state.positions.insert(top, (x, y)) == Some((x, y)) {
                return;
            }
            configure_notify(&state, top, &mut out);
        }
        self.send(out);
    }

    /// The host resized a top-level: tell the client, which redraws.
    pub(crate) fn resized(&self, top: u32, w: u32, h: u32) {
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            let Some(win) = state.windows.get_mut(&top) else {
                return;
            };
            let (w, h) = (w.clamp(1, 32767) as u16, h.clamp(1, 32767) as u16);
            if (win.w, win.h) == (w, h) {
                return;
            }
            win.w = w;
            win.h = h;
            configure_notify(&state, top, &mut out);
            expose_tree(&state, top, &mut out);
        }
        self.send(out);
    }

    /// The host's close button: WM_DELETE_WINDOW when the client takes it
    /// (and the window stays until it acts), else the client is cut off.
    pub(crate) fn close_requested(&self, top: u32) -> bool {
        let mut out = Outbox::new();
        let owner;
        {
            let mut state = self.state();
            let Some(w) = state.windows.get(&top) else {
                return true;
            };
            owner = w.owner;
            let protocols = state.atoms.intern("WM_PROTOCOLS");
            let delete = state.atoms.intern("WM_DELETE_WINDOW");
            let takes_delete =
                state
                    .properties
                    .get(&(top, protocols))
                    .is_some_and(|(_, _, data)| {
                        data.as_chunks::<4>()
                            .0
                            .iter()
                            .any(|a| u32::from_le_bytes(*a) == delete)
                    });
            if takes_delete {
                let mut e = [0u8; 32];
                e[0] = CLIENT_MESSAGE;
                e[1] = 32;
                e[4..8].copy_from_slice(&top.to_le_bytes());
                e[8..12].copy_from_slice(&protocols.to_le_bytes());
                e[12..16].copy_from_slice(&delete.to_le_bytes());
                e[16..20].copy_from_slice(&self.time().to_le_bytes());
                out.push((owner, e.into()));
            }
        }
        if !out.is_empty() {
            self.send(out);
            return false;
        }
        self.cut_off(owner);
        true
    }

    /// Pointer input on a top-level (its coordinates).
    pub(crate) fn pointer(&self, top: u32, input: Pointer, x: i32, y: i32, mods: ModState) {
        let time = self.time();
        let mut out = Outbox::new();
        let reshaped;
        {
            let mut state = self.state();
            if !state.windows.contains_key(&top) {
                return;
            }
            let group = state.group;
            xkb::state_changed(&mut state, mods, group, time, &mut out);
            let (tx, ty) = state.root_origin(top).unwrap_or((0, 0));
            let root = (tx + x, ty + y);
            // Over a popup (a menu), the pointer is in it, whichever host
            // window reports it: the one pressed keeps the mouse until the
            // release, which X gives the menu that opened meanwhile.
            let path = match input {
                Pointer::Leave => Vec::new(),
                _ => match state.popup_at(root).filter(|&(id, _, _)| id != top) {
                    Some((popup, px, py)) => state.path_at(popup, root.0 - px, root.1 - py),
                    None => state.path_at(top, x, y),
                },
            };
            let held = state.buttons;
            // Where the event is, for XInput 2 (buttons as before it).
            let xi_at = |state: &State, window: u32| xinput::At {
                time,
                root,
                local: local(state, window, root),
                mods,
                buttons: held,
                group,
            };
            // Enter and leave, for the deepest window only (not during a
            // press: the grab keeps the pointer's window).
            let deepest = path.last().copied();
            if state.grab.is_none() && state.xi_grab.is_none() && deepest != state.hovered {
                let mods = mods | state.buttons;
                // Whether the window is the focus window or inside it (a menu
                // that took this for its own focus took the focus away).
                let focused =
                    |state: &State, w: u32| state.focus.is_some_and(|f| state.inside(w, f));
                if let Some(old) = state.hovered.take() {
                    let local = local(&state, old, root);
                    let mut e = event_bytes(LEAVE_NOTIFY, 0, old, 0, time, root, local, mods);
                    e[31] = 0x2 | u8::from(focused(&state, old));
                    listeners(&state, old, LEAVE_WINDOW_MASK, e, &mut out);
                    for client in xinput::listeners(&state, old, xinput::LEAVE) {
                        let at = xi_at(&state, old);
                        let e =
                            xinput::crossing_event(xinput::LEAVE, old, focused(&state, old), &at);
                        out.push((client, e));
                    }
                }
                if let Some(new) = deepest {
                    let local = local(&state, new, root);
                    let mut e = event_bytes(ENTER_NOTIFY, 0, new, 0, time, root, local, mods);
                    e[31] = 0x2 | u8::from(focused(&state, new));
                    listeners(&state, new, ENTER_WINDOW_MASK, e, &mut out);
                    for client in xinput::listeners(&state, new, xinput::ENTER) {
                        let at = xi_at(&state, new);
                        let e =
                            xinput::crossing_event(xinput::ENTER, new, focused(&state, new), &at);
                        out.push((client, e));
                    }
                }
                state.hovered = deepest;
            }
            // An active GrabPointer takes every pointer event it selected.
            let grabbed = |state: &State, mask: u32| {
                state
                    .pointer_grab
                    .map(|(window, client, m, _)| (m & mask != 0).then_some((window, client)))
            };
            match input {
                Pointer::Leave => {}
                Pointer::Press(button) => {
                    // A passive grab (GrabButton) the press makes active.
                    if state.pointer_grab.is_none()
                        && state.grab.is_none()
                        && let Some(g) = grabs::button_grab_for(&state, &path, button, mods)
                    {
                        state.pointer_grab =
                            Some((g.window, g.client, g.mask | BUTTON_PRESS_MASK, g.cursor));
                        state.passive_pointer = Some((g.window, g.client));
                    }
                    let target = grabbed(&state, BUTTON_PRESS_MASK)
                        .unwrap_or_else(|| propagate(&state, &path, BUTTON_PRESS_MASK));
                    if let Some((window, client)) = target {
                        let e = event_bytes(
                            BUTTON_PRESS,
                            button,
                            window,
                            child_below(&path, window),
                            time,
                            root,
                            local(&state, window, root),
                            mods | state.buttons,
                        );
                        out.push((client, e.into()));
                        if state.grab.is_none() && state.pointer_grab.is_none() {
                            state.grab = Some((window, client));
                        }
                    }
                    state.buttons |= button_mask(button);
                }
                Pointer::Release(button) => {
                    let held = state.buttons;
                    state.buttons &= !button_mask(button);
                    let target = grabbed(&state, BUTTON_RELEASE_MASK).unwrap_or_else(|| {
                        state
                            .grab
                            .filter(|&(w, c)| state.mask_of(w, c) & BUTTON_RELEASE_MASK != 0)
                            .or_else(|| {
                                if state.grab.is_some() {
                                    None
                                } else {
                                    propagate(&state, &path, BUTTON_RELEASE_MASK)
                                }
                            })
                    });
                    if let Some((window, client)) = target {
                        let e = event_bytes(
                            BUTTON_RELEASE,
                            button,
                            window,
                            child_below(&path, window),
                            time,
                            root,
                            local(&state, window, root),
                            mods | held,
                        );
                        out.push((client, e.into()));
                    }
                    if state.buttons == 0 {
                        state.grab = None;
                        // The grab the press made ends with the buttons up.
                        if let Some(passive) = state.passive_pointer.take()
                            && state
                                .pointer_grab
                                .is_some_and(|(w, c, ..)| (w, c) == passive)
                        {
                            state.pointer_grab = None;
                        }
                    }
                }
                Pointer::Move => {
                    let motion = POINTER_MOTION_MASK
                        | if state.buttons != 0 {
                            BUTTON_MOTION_MASKS
                        } else {
                            0
                        };
                    let target = grabbed(&state, motion).unwrap_or_else(|| match state.grab {
                        Some((window, client)) => (state.mask_of(window, client) & motion != 0)
                            .then_some((window, client)),
                        None => propagate(&state, &path, motion),
                    });
                    if let Some((window, client)) = target {
                        let e = event_bytes(
                            MOTION_NOTIFY,
                            0,
                            window,
                            child_below(&path, window),
                            time,
                            root,
                            local(&state, window, root),
                            mods | state.buttons,
                        );
                        out.push((client, e.into()));
                    }
                }
            }
            // XInput 2, besides: GPUI takes the pointer only this way. A
            // press delivered so keeps the pointer for its window until
            // the buttons are up.
            if state
                .xi_device_grab
                .is_some_and(|(w, ..)| !state.viewable(w))
            {
                state.xi_device_grab = None;
            }
            if state.pointer_grab.is_none() {
                let (event, detail) = match input {
                    Pointer::Leave => (None, 0),
                    Pointer::Press(b) => (Some(xinput::BUTTON_PRESS), b as u32),
                    Pointer::Release(b) => (Some(xinput::BUTTON_RELEASE), b as u32),
                    Pointer::Move => (Some(xinput::MOTION), 0),
                };
                if let Some(event) = event {
                    let target = if let Some((w, c, mask, owner_events)) = state.xi_device_grab {
                        // Grabbed: to the grab window, as its mask says (with
                        // owner events, the client's own windows first).
                        owner_events
                            .then(|| xinput::target(&state, &path, event))
                            .flatten()
                            .filter(|&(_, client)| client == c)
                            .or_else(|| (mask & (1 << event) != 0).then_some((w, c)))
                    } else {
                        match state.xi_grab {
                            Some((w, c)) => xinput::selected(&state, w, c, event).then_some((w, c)),
                            None => xinput::target(&state, &path, event),
                        }
                    };
                    if let Some((window, client)) = target {
                        let child = child_below(&path, window);
                        let e = xinput::device_event(
                            event,
                            detail,
                            window,
                            child,
                            &xi_at(&state, window),
                        );
                        out.push((client, e));
                        if event == xinput::BUTTON_PRESS
                            && state.xi_grab.is_none()
                            && state.xi_device_grab.is_none()
                        {
                            state.xi_grab = Some((window, client));
                        }
                    }
                }
            }
            if state.buttons == 0 {
                state.xi_grab = None;
            }
            reshaped = state.update_cursor();
        }
        prefer_xi2(&mut out);
        self.send(out);
        if let Some(top) = reshaped {
            self.damage(top);
        }
    }

    /// A key on a top-level: to the window under the pointer, or up to the
    /// first that listens.
    pub(crate) fn key(&self, top: u32, name: &str, press: bool, mods: ModState) {
        let time = self.time();
        let mut out = Outbox::new();
        {
            let mut state = self.state();
            let Some(key) = keymap::press(name, state.group) else {
                // Names only, never typed characters.
                if name.chars().count() > 1 {
                    log::debug!("key {name:?}: not on the keyboard");
                }
                return;
            };
            let keycode = key.code;
            let mods = if key.shift {
                mods | keymap::SHIFT
            } else {
                mods
            };
            let group = key.group.filter(|_| press).unwrap_or(state.group);
            xkb::state_changed(&mut state, mods, group, time, &mut out);
            // XKB clients find the group in the state's bits 13-14.
            let state_for = |state: &State, client: u32| {
                let group = if state.xkb_events.contains_key(&client) {
                    (state.group as u16) << 13
                } else {
                    0
                };
                mods | state.buttons | group
            };
            let hovered = state.hovered.filter(|h| state.toplevel(*h) == Some(top));
            // The focus window (or the window under the pointer, when it is
            // inside it), as X does; else the pointer's window.
            let start = match state.focus.filter(|f| state.toplevel(*f) == Some(top)) {
                Some(focus) => hovered.filter(|h| state.inside(*h, focus)).unwrap_or(focus),
                None => hovered.unwrap_or(top),
            };
            // A passive grab (GrabKey) the press makes active.
            if press
                && state.keyboard_grab.is_none()
                && let Some((window, client)) = grabs::key_grab_for(&state, start, keycode, mods)
            {
                state.keyboard_grab = Some((window, client));
                state.xi_key_grab = None;
                state.passive_key = Some((keycode, window, client));
            }
            let (code, mask, event) = if press {
                (KEY_PRESS, KEY_PRESS_MASK, xinput::KEY_PRESS)
            } else {
                (KEY_RELEASE, KEY_RELEASE_MASK, xinput::KEY_RELEASE)
            };
            let root = state.root_origin(top).unwrap_or((0, 0));
            let core = |state: &State, window: u32, client: u32| {
                let mods = state_for(state, client);
                event_bytes(code, keycode, window, 0, time, root, (0, 0), mods).into()
            };
            let xi2 = |state: &State, window: u32, child: u32| {
                let at = xinput::At {
                    time,
                    root,
                    local: (0, 0),
                    mods,
                    buttons: state.buttons,
                    group: state.group,
                };
                xinput::key_event(event, keycode, window, child, &at)
            };
            // From the window the keys start at, up to its top-level.
            let mut path = Vec::new();
            let mut id = start;
            for _ in 0..64 {
                path.insert(0, id);
                match state.windows.get(&id) {
                    Some(w) if w.parent != ROOT => id = w.parent,
                    _ => break,
                }
            }
            if let Some((window, client)) = state.keyboard_grab {
                match state.xi_key_grab {
                    None => out.push((client, core(&state, window, client))),
                    // To the grab window, as the grab's mask says; with
                    // owner events, the client's own windows first.
                    Some((mask, owner_events)) => {
                        let own = path.iter().rev().copied().find(|id| {
                            owner_events
                                && state.windows.get(id).is_some_and(|w| {
                                    xinput::keyboard_clients(w, event).any(|c| c == client)
                                })
                        });
                        let to = own.or_else(|| (mask & (1 << event) != 0).then_some(window));
                        if let Some(to) = to {
                            out.push((client, xi2(&state, to, child_below(&path, to))));
                        }
                    }
                }
                // The grab the press made ends with its release.
                if !press && state.passive_key == Some((keycode, window, client)) {
                    state.keyboard_grab = None;
                    state.passive_key = None;
                }
                drop(state);
                self.send(out);
                return;
            }
            // Up the path to the first window with someone to tell. A client
            // that takes keys there through XInput 2 does not get them in
            // the core protocol as well.
            let deliver = |state: &State, path: &[u32], out: &mut Outbox| {
                path.iter().rev().any(|&id| {
                    let Some(w) = state.windows.get(&id) else {
                        return false;
                    };
                    let xi: Vec<u32> = xinput::keyboard_clients(w, event).collect();
                    let plain = w
                        .masks
                        .iter()
                        .find(|&(c, m)| m & mask != 0 && !xi.contains(c))
                        .map(|(&c, _)| c);
                    for &client in &xi {
                        out.push((client, xi2(state, id, child_below(path, id))));
                    }
                    if let Some(client) = plain {
                        out.push((client, core(state, id, client)));
                    }
                    !xi.is_empty() || plain.is_some()
                })
            };
            // Nobody takes keys there (xterm's shell window, with the
            // pointer outside the window): its largest window that does
            // (xterm's terminal). Under X the window manager's focus would
            // have brought them there; here the host window has the keys
            // whatever the pointer does.
            if !deliver(&state, &path, &mut out)
                && let Some(inner) = state.key_window(start, mask, event)
            {
                path.extend(state.path_between(start, inner));
                deliver(&state, &path, &mut out);
            }
        }
        self.send(out);
    }
}

/// A root point in a window's coordinates.
fn local(state: &State, window: u32, root: (i32, i32)) -> (i32, i32) {
    let (ox, oy) = state.root_origin(window).unwrap_or((0, 0));
    (root.0 - ox, root.1 - oy)
}

fn focus_event(code: u8, window: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = code;
    e[1] = 3; // Nonlinear
    e[4..8].copy_from_slice(&window.to_le_bytes());
    e
}

/// FocusIn or FocusOut of a window, in the core protocol and in XInput 2:
/// a client that selected both gets both, as from Xorg.
fn tell_focus(state: &State, window: u32, focused: bool, out: &mut Outbox) {
    let (core, xi) = if focused {
        (FOCUS_IN, xinput::FOCUS_IN)
    } else {
        (FOCUS_OUT, xinput::FOCUS_OUT)
    };
    let event = focus_event(core, window);
    listeners(state, window, FOCUS_CHANGE_MASK, event, out);
    let Some(w) = state.windows.get(&window) else {
        return;
    };
    let at = xinput::At {
        time: 0, // CurrentTime
        root: state.root_origin(window).unwrap_or((0, 0)),
        local: (0, 0),
        mods: state.mods,
        buttons: state.buttons,
        group: state.group,
    };
    for client in xinput::keyboard_clients(w, xi) {
        out.push((client, xinput::focus_event(xi, window, &at)));
    }
}

/// Moves the input focus, with FocusOut and FocusIn.
fn set_focus(state: &mut State, focus: Option<u32>, out: &mut Outbox) {
    if state.focus == focus {
        return;
    }
    let suspended = std::mem::take(&mut state.focus_suspended);
    if let Some(old) = state.focus.filter(|_| !suspended) {
        tell_focus(state, old, false, out);
    }
    state.focus = focus;
    if let Some(new) = focus {
        tell_focus(state, new, true, out);
    }
}

fn button_mask(button: u8) -> ModState {
    match button {
        1..=5 => 0x100 << (button - 1),
        _ => 0,
    }
}

/// From the deepest window up: the first with a client listening for
/// `mask`.
fn propagate(state: &State, path: &[u32], mask: u32) -> Option<(u32, u32)> {
    for &id in path.iter().rev() {
        let w = state.windows.get(&id)?;
        if let Some((&client, _)) = w.masks.iter().find(|(_, m)| **m & mask != 0) {
            return Some((id, client));
        }
    }
    None
}

/// The child of `window` on the path to the pointer (0: none).
fn child_below(path: &[u32], window: u32) -> u32 {
    path.iter()
        .position(|&id| id == window)
        .and_then(|i| path.get(i + 1))
        .copied()
        .unwrap_or(0)
}

/// A client that takes an input event through XInput 2 does not get it in
/// the core protocol as well (X delivers one or the other): Chrome took a
/// press twice, opening its menu with one and closing it with the other.
/// Key, button and motion events have the same numbers in both.
fn prefer_xi2(out: &mut Outbox) {
    let xi2: HashSet<(u32, u8)> = out
        .iter()
        .filter(|(_, e)| e.len() >= 10 && e[0] == GENERIC_EVENT && e[1] == XINPUT)
        .filter_map(|(client, e)| {
            let kind = u16::from_le_bytes([e[8], e[9]]);
            (2..=6).contains(&kind).then_some((*client, kind as u8))
        })
        .collect();
    if !xi2.is_empty() {
        out.retain(|(client, e)| !xi2.contains(&(*client, e[0] & 0x7f)));
    }
}

/// Key, button, motion, enter and leave events share this layout.
#[allow(clippy::too_many_arguments)]
fn event_bytes(
    code: u8,
    detail: u8,
    window: u32,
    child: u32,
    time: u32,
    root: (i32, i32),
    local: (i32, i32),
    state: ModState,
) -> [u8; 32] {
    let mut e = Out::default();
    e.u8(code)
        .u8(detail)
        .u16(0)
        .u32(time)
        .u32(ROOT)
        .u32(window)
        .u32(child)
        .i16(clamp16(root.0))
        .i16(clamp16(root.1))
        .i16(clamp16(local.0))
        .i16(clamp16(local.1))
        .u16(state);
    if code == ENTER_NOTIFY || code == LEAVE_NOTIFY {
        // Mode Normal; same screen and focus.
        e.u8(0).u8(0x3);
    } else {
        // Same screen.
        e.u8(1).u8(0);
    }
    e.0.try_into().expect("32 bytes")
}

/// An event to every client listening on `window` for `mask`.
fn listeners(state: &State, window: u32, mask: u32, event: [u8; 32], out: &mut Outbox) {
    if let Some(w) = state.windows.get(&window) {
        for (&client, &m) in &w.masks {
            if m & mask != 0 {
                out.push((client, event.into()));
            }
        }
    }
}

/// An event to whoever listens on `window` for StructureNotify, and on its
/// parent for SubstructureNotify; `build` gets the receiving window.
fn structure_event(state: &State, window: u32, build: impl Fn(u32) -> [u8; 32], out: &mut Outbox) {
    let Some(w) = state.windows.get(&window) else {
        return;
    };
    for (&client, &m) in &w.masks {
        if m & STRUCTURE_NOTIFY_MASK != 0 {
            out.push((client, build(window).into()));
        }
    }
    let parent_masks = if w.parent == ROOT {
        Some(&state.root_masks)
    } else {
        state.windows.get(&w.parent).map(|p| &p.masks)
    };
    for (&client, &m) in parent_masks.into_iter().flatten() {
        if m & SUBSTRUCTURE_NOTIFY_MASK != 0 {
            out.push((client, build(w.parent).into()));
        }
    }
}

/// MapNotify of a window mapped by the server (a dockapp's icon window).
fn map_notify(state: &State, window: u32, out: &mut Outbox) {
    let over = state.windows[&window].override_redirect;
    structure_event(
        state,
        window,
        |event| {
            let mut e = Out::default();
            e.u8(MAP_NOTIFY)
                .u8(0)
                .u16(0)
                .u32(event)
                .u32(window)
                .u8(over as u8)
                .zeros(19);
            e.0.try_into().expect("32 bytes")
        },
        out,
    );
}

fn configure_notify(state: &State, window: u32, out: &mut Outbox) {
    let w = &state.windows[&window];
    let (mut x, mut y, width, height, border, over) =
        (w.x, w.y, w.w, w.h, w.border, w.override_redirect);
    // A top-level is where its host window is.
    if w.parent == ROOT
        && let Some(&(px, py)) = state.positions.get(&window)
    {
        (x, y) = (clamp16(px), clamp16(py));
    }
    structure_event(
        state,
        window,
        |event| {
            let mut e = Out::default();
            e.u8(CONFIGURE_NOTIFY)
                .u8(0)
                .u16(0)
                .u32(event)
                .u32(window)
                .u32(0)
                .i16(x)
                .i16(y)
                .u16(width)
                .u16(height)
                .u16(border)
                .u8(over as u8)
                .zeros(5);
            e.0.try_into().expect("32 bytes")
        },
        out,
    );
}

fn expose_event(window: u32, x: u16, y: u16, w: u16, h: u16) -> [u8; 32] {
    let mut e = Out::default();
    e.u8(EXPOSE)
        .u8(0)
        .u16(0)
        .u32(window)
        .u16(x)
        .u16(y)
        .u16(w)
        .u16(h)
        .u16(0)
        .zeros(14);
    e.0.try_into().expect("32 bytes")
}

/// Expose for a window and its viewable descendants (they show now).
fn expose_tree(state: &State, window: u32, out: &mut Outbox) {
    let mut stack = vec![window];
    while let Some(id) = stack.pop() {
        if !state.viewable(id) {
            continue;
        }
        let w = &state.windows[&id];
        listeners(
            state,
            id,
            EXPOSURE_MASK,
            expose_event(id, 0, 0, w.w, w.h),
            out,
        );
        stack.extend(state.children(id));
    }
}

/// What an X id names.
enum Target {
    Root,
    Native(NativeWindow),
    Client(u32),
}

/// Little-endian request reader; short requests read as zeros.
struct In<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> In<'a> {
    fn u8(&mut self) -> u8 {
        let v = self.b.get(self.p).copied().unwrap_or(0);
        self.p += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes([self.u8(), self.u8()])
    }
    fn i16(&mut self) -> i16 {
        self.u16() as i16
    }
    fn u32(&mut self) -> u32 {
        u32::from_le_bytes([self.u8(), self.u8(), self.u8(), self.u8()])
    }
    fn skip(&mut self, n: usize) {
        self.p += n;
    }
    fn bytes(&mut self, n: usize) -> &'a [u8] {
        let start = self.p.min(self.b.len());
        let end = (self.p + n).min(self.b.len());
        self.p += n;
        &self.b[start..end]
    }
    fn left(&self) -> usize {
        self.b.len().saturating_sub(self.p)
    }
}

/// Little-endian reply writer.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn i16(&mut self, v: i16) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    fn zeros(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len() + n, 0);
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }
    fn pad(&mut self) -> &mut Self {
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0);
        }
        self
    }
}

fn pad4(n: usize) -> usize {
    n.div_ceil(4) * 4
}

fn clamp16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

fn clamp_u16(v: u32) -> u16 {
    v.min(u16::MAX as u32) as u16
}

/// A reply: `body` is what follows the 8-byte header (at least 24 bytes).
fn reply(seq: u16, data1: u8, mut body: Vec<u8>) -> Vec<u8> {
    if body.len() < 24 {
        body.resize(24, 0);
    }
    body.resize(pad4(body.len()), 0);
    let mut out = Vec::with_capacity(8 + body.len());
    out.push(1);
    out.push(data1);
    out.extend(seq.to_le_bytes());
    out.extend((((body.len() - 24) / 4) as u32).to_le_bytes());
    out.extend(body);
    out
}

/// A reply or event x11rb-protocol serialized: padded, with our sequence
/// number and its length (past the first 32 bytes, in 4-byte units).
fn sized(seq: u16, bytes: impl Into<Vec<u8>>) -> Vec<u8> {
    let mut bytes = bytes.into();
    bytes.resize(pad4(bytes.len()).max(32), 0);
    bytes[2..4].copy_from_slice(&seq.to_le_bytes());
    let units = ((bytes.len() - 32) / 4) as u32;
    bytes[4..8].copy_from_slice(&units.to_le_bytes());
    bytes
}

fn error(seq: u16, code: u8, bad: u32, major: u8, minor: u8) -> Vec<u8> {
    let mut out = Out::default();
    out.u8(0)
        .u8(code)
        .u16(seq)
        .u32(bad)
        .u16(minor as u16)
        .u8(major)
        .zeros(21);
    out.0
}

/// One client, from the connection setup until it hangs up.
pub(crate) fn serve(
    mut reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    close: Box<dyn Fn() + Send + Sync>,
    shared: &Shared,
    client: u32,
    who: &Party,
) -> io::Result<()> {
    let conn = Arc::new(Conn {
        writer: Mutex::new(writer),
        seq: AtomicU32::new(0),
        big: AtomicBool::new(false),
        close,
        cut: AtomicBool::new(false),
    });
    if !setup(&mut reader, &mut **lock(&conn.writer), shared, client)? {
        return Ok(());
    }
    lock(&shared.conns).insert(client, conn.clone());
    let result = requests(&mut reader, &conn, shared, client, who);
    lock(&shared.conns).remove(&client);
    disconnect(shared, client);
    result
}

fn requests(
    reader: &mut Box<dyn Read + Send>,
    conn: &Conn,
    shared: &Shared,
    client: u32,
    who: &Party,
) -> io::Result<()> {
    let mut seq: u16 = 0;
    let mut header = [0u8; 4];
    let mut body = Vec::new();
    loop {
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        }
        if conn.cut.load(Ordering::Relaxed) {
            return Ok(());
        }
        seq = seq.wrapping_add(1);
        conn.seq.store(seq as u32, Ordering::Relaxed);
        let major = header[0];
        let mut units = u16::from_le_bytes([header[2], header[3]]) as usize;
        let mut head = 4;
        if units == 0 && conn.big.load(Ordering::Relaxed) {
            // BIG-REQUESTS: the length follows, in 32 bits.
            let mut long = [0u8; 4];
            reader.read_exact(&mut long)?;
            units = u32::from_le_bytes(long) as usize;
            head = 8;
        }
        if units * 4 < head || units > BIG_REQUEST_UNITS as usize {
            lock(&conn.writer).write_all(&error(seq, BAD_LENGTH, 0, major, header[1]))?;
            return Ok(());
        }
        body.resize(units * 4 - head, 0);
        reader.read_exact(&mut body)?;
        let mut ctx = Ctx {
            shared,
            client,
            seq,
            out: Outbox::new(),
            damaged: None,
            extra: None,
            big_requests: false,
        };
        activity::look(shared, client, who, major, header[1], &body);
        let reply = request(&mut ctx, major, header[1], &body);
        if let Some(bytes) = reply {
            lock(&conn.writer).write_all(&bytes)?;
        }
        let Ctx {
            out,
            damaged,
            extra,
            big_requests,
            ..
        } = ctx;
        if big_requests {
            conn.big.store(true, Ordering::Relaxed);
        }
        shared.send(out);
        if let Some(event) = extra {
            shared.host(event);
        }
        if let Some(top) = damaged {
            shared.damage(top);
        }
    }
}

/// A client went away: its windows, contexts and fonts go too.
fn disconnect(shared: &Shared, client: u32) {
    let mut gone = Vec::new();
    {
        let mut state = shared.state();
        let owned: Vec<u32> = state
            .windows
            .iter()
            .filter(|(_, w)| w.owner == client)
            .map(|(&id, _)| id)
            .collect();
        for id in owned {
            if state
                .windows
                .get(&id)
                .is_some_and(|w| w.parent == ROOT && w.mapped)
            {
                gone.push(id);
            }
            state.windows.remove(&id);
            state.properties.retain(|(w, _), _| *w != id);
        }
        for w in state.windows.values_mut() {
            w.masks.remove(&client);
            w.xi_masks.remove(&client);
        }
        state.xkb_events.remove(&client);
        state.counters.retain(|_, (owner, _)| *owner != client);
        state.fences.retain(|_, (owner, _)| *owner != client);
        let present = std::mem::take(&mut state.present);
        state.present = present
            .into_iter()
            .filter(|(_, (w, c, _))| *c != client && state.windows.contains_key(w))
            .collect();
        if state.xi_grab.is_some_and(|(_, c)| c == client) {
            state.xi_grab = None;
        }
        if state.xi_device_grab.is_some_and(|(_, c, ..)| c == client) {
            state.xi_device_grab = None;
        }
        state.glx_contexts.retain(|_, c| *c != client);
        state.root_xi.remove(&client);
        state.swipes.forget(client);
        state.root_masks.remove(&client);
        state.gcs.retain(|_, gc| gc.owner != client);
        state.pixmaps.retain(|_, p| p.owner != client);
        render::forget(&mut state, client);
        state.fonts.retain(|_, (owner, ..)| *owner != client);
        let fonts = std::mem::take(&mut state.glyph_cursors);
        state.glyph_cursors = fonts
            .into_iter()
            .filter(|(_, (font, _))| state.fonts.contains_key(font))
            .collect();
        state.selections.retain(|_, (_, owner)| *owner != client);
        if state.pointer_grab.is_some_and(|(_, c, ..)| c == client) {
            state.pointer_grab = None;
        }
        if state.keyboard_grab.is_some_and(|(_, c)| c == client) {
            state.keyboard_grab = None;
        }
        if state.focus.is_some_and(|f| !state.windows.contains_key(&f)) {
            state.focus = None;
        }
        let tops: HashSet<u32> = state.windows.keys().copied().collect();
        state
            .dockapps
            .retain(|icon, leader| tops.contains(icon) && tops.contains(leader));
        gone.extend(tray::take_dead(&mut state));
        shape::forget_dead(&mut state);
        present::forget_dead(&mut state);
        grabs::forget(&mut state, Some(client));
        state.shapes.retain(|top, _| tops.contains(top));
        state.handles.retain(|top, _| tops.contains(top));
        if state
            .hovered
            .is_some_and(|h| !state.windows.contains_key(&h))
        {
            state.hovered = None;
        }
        if state.grab.is_some_and(|(_, c)| c == client) {
            state.grab = None;
            state.buttons = 0;
        }
    }
    for id in gone {
        shared.host(HostEvent::Destroyed(id));
    }
}

/// The setup reply that says no.
fn refuse(writer: &mut dyn Write, reason: &[u8]) -> io::Result<bool> {
    let mut out = Out::default();
    out.u8(0)
        .u8(reason.len() as u8)
        .u16(11)
        .u16(0)
        .u16((pad4(reason.len()) / 4) as u16)
        .bytes(reason)
        .pad();
    writer.write_all(&out.0)?;
    Ok(false)
}

/// The connection setup: little-endian clients only (every platform we run
/// on); the client must present the server's MIT-MAGIC-COOKIE-1.
fn setup(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    shared: &Shared,
    client: u32,
) -> io::Result<bool> {
    let dpi = shared
        .state()
        .look
        .as_ref()
        .and_then(|l| l.dpi)
        .unwrap_or(96)
        .max(1);
    let mut head = [0u8; 12];
    reader.read_exact(&mut head)?;
    let name_len = u16::from_le_bytes([head[6], head[7]]) as usize;
    let data_len = u16::from_le_bytes([head[8], head[9]]) as usize;
    let mut auth = vec![0u8; pad4(name_len) + pad4(data_len)];
    reader.read_exact(&mut auth)?;
    if head[0] != b'l' {
        return refuse(writer, b"PawShell's X server speaks little-endian only");
    }
    let name = &auth[..name_len];
    let data = &auth[pad4(name_len)..pad4(name_len) + data_len];
    if !auth::accepts(&shared.cookie, name, data) {
        log::debug!("X client {client} refused: bad or missing authorization");
        return refuse(writer, b"Authorization required: MIT-MAGIC-COOKIE-1");
    }
    let screen = shared.native.screen();
    let vendor = b"PawShell";
    let mut s = Out::default();
    s.u32(1) // release
        .u32((client & 0xff) << 21) // resource id base
        .u32(CLIENT_ID_MASK)
        .u32(0) // motion buffer
        .u16(vendor.len() as u16)
        .u16(u16::MAX) // maximum request length (units)
        .u8(1) // screens
        .u8(4) // pixmap formats
        .u8(0) // image byte order: LSB first
        .u8(0) // bitmap bit order
        .u8(32) // scanline unit
        .u8(32) // scanline pad
        .u8(keymap::MIN_KEYCODE)
        .u8(255) // max keycode
        .zeros(4)
        .bytes(vendor)
        .pad();
    for (depth, bpp) in [(1u8, 1u8), (8, 8), (24, 32), (32, 32)] {
        s.u8(depth).u8(bpp).u8(32).zeros(5);
    }
    // The screen: true colour, 24 bits in 32-bit pixels (BGRX in memory).
    s.u32(ROOT)
        .u32(COLORMAP)
        .u32(0x00ff_ffff) // white
        .u32(0) // black
        .u32(0) // current input masks
        .u16(clamp_u16(screen.w))
        .u16(clamp_u16(screen.h))
        .u16(clamp_u16(screen.w * 254 / (dpi * 10))) // in mm
        .u16(clamp_u16(screen.h * 254 / (dpi * 10)))
        .u16(1)
        .u16(1)
        .u32(VISUAL)
        .u8(0) // backing stores: never
        .u8(0) // save unders
        .u8(24)
        .u8(4); // depths
    let true_color = |s: &mut Out, visual: u32| {
        s.u32(visual)
            .u8(4) // TrueColor
            .u8(8)
            .u16(256)
            .u32(0x00ff_0000)
            .u32(0x0000_ff00)
            .u32(0x0000_00ff)
            .zeros(4);
    };
    s.u8(24).u8(0).u16(1).zeros(4);
    true_color(&mut s, VISUAL);
    s.u8(1).u8(0).u16(0).zeros(4);
    s.u8(8).u8(0).u16(0).zeros(4);
    // ARGB (premultiplied): see-through windows, as with a compositor.
    s.u8(32).u8(0).u16(1).zeros(4);
    true_color(&mut s, VISUAL32);
    let mut out = Out::default();
    out.u8(1)
        .u8(0)
        .u16(11)
        .u16(0)
        .u16((s.0.len() / 4) as u16)
        .bytes(&s.0);
    writer.write_all(&out.0)?;
    Ok(true)
}

/// One request being handled.
struct Ctx<'a> {
    shared: &'a Shared,
    client: u32,
    seq: u16,
    out: Outbox,
    /// A top-level drawn into: repainted after the request.
    damaged: Option<u32>,
    /// A tray icon or a desktop window, told to the host after the request.
    extra: Option<HostEvent>,
    /// BigReqEnable: long requests from the next one on.
    big_requests: bool,
}

/// Window attributes from a value list (CreateWindow,
/// ChangeWindowAttributes).
#[derive(Default)]
struct WindowValues {
    /// Raw pixel.
    background: Option<u32>,
    override_redirect: Option<bool>,
    events: Option<u32>,
    /// 0: none.
    cursor: Option<u32>,
}

fn window_values(r: &mut In, mask: u32) -> WindowValues {
    let mut values = WindowValues::default();
    for bit in 0..15 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let v = r.u32();
        match bit {
            1 => values.background = Some(v),
            9 => values.override_redirect = Some(v != 0),
            11 => values.events = Some(v),
            14 => values.cursor = Some(v),
            _ => {}
        }
    }
    values
}

/// GC values from a value list (CreateGC, ChangeGC).
fn gc_values(r: &mut In, mask: u32, gc: &mut Gc) {
    for bit in 0..23 {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let v = r.u32();
        match bit {
            0 => gc.function = v as u8,
            2 => gc.foreground = v,
            3 => gc.background = v,
            4 => gc.line_width = v as u16,
            5 => gc.line_style = v as u8,
            6 => gc.cap_style = v as u8,
            7 => gc.join_style = v as u8,
            14 => gc.font = Some(v),
            16 => gc.exposures = v != 0,
            17 => gc.clip_origin.0 = v as i16,
            18 => gc.clip_origin.1 = v as i16,
            // A clip mask: None clears the clip; bitmaps are not followed.
            19 => gc.clip = None,
            21 => gc.dashes = vec![(v as u8).max(1)],
            22 => gc.arc_mode = v as u8,
            _ => {}
        }
    }
}

impl Ctx<'_> {
    fn error(&self, code: u8, bad: u32, major: u8, minor: u8) -> Option<Vec<u8>> {
        Some(error(self.seq, code, bad, major, minor))
    }

    fn target(&self, id: u32) -> Option<Target> {
        target(self.shared, id)
    }

    /// Records primitives in a client window or pixmap (drawing on
    /// anything else is dropped). What covers the whole drawable starts its
    /// list afresh.
    /// (Colours already converted.)
    fn draw(&mut self, drawable: u32, ops: Vec<Op>) {
        self.draw_with(drawable, &[], ops, false, false);
    }

    /// The same, `areas` of the drawable made see-through first.
    fn draw_over(&mut self, drawable: u32, areas: &[draw::Area], ops: Vec<Op>) {
        self.draw_with(drawable, areas, ops, false, false);
    }

    /// Primitives drawn with a GC: through its clip, with its function.
    fn draw_gc(&mut self, drawable: u32, gc: &Gc, ops: Vec<Op>) {
        self.draw_with(drawable, &[], gc.clipped(ops), gc.function == 6, true);
    }

    fn draw_with(
        &mut self,
        drawable: u32,
        erase: &[draw::Area],
        ops: Vec<Op>,
        xor: bool,
        convert: bool,
    ) {
        if ops.is_empty() && erase.is_empty() {
            return;
        }
        let mut state = self.shared.state();
        let (list, w, h, depth): (&mut Vec<Op>, i32, i32, u8) =
            if let Some(win) = state.windows.get_mut(&drawable) {
                let (w, h, depth) = (win.w as i32, win.h as i32, win.depth());
                (&mut win.ops, w, h, depth)
            } else if let Some(pixmap) = state.pixmaps.get_mut(&drawable) {
                let (w, h, depth) = (pixmap.w as i32, pixmap.h as i32, pixmap.depth);
                (pixmap.list(), w, h, depth)
            } else {
                return;
            };
        for &area in erase {
            draw::erase(list, area);
        }
        for mut op in ops {
            if convert {
                set_colors(&mut op, depth);
            }
            if xor {
                // Drawn again: taken away.
                let from = list.len().saturating_sub(256);
                let twin = list[from..]
                    .iter()
                    .rposition(|o| matches!(o, Op::Xor(x) if **x == op));
                match twin {
                    Some(i) => {
                        list.remove(from + i);
                    }
                    None => list.push(Op::Xor(Box::new(op))),
                }
                continue;
            }
            if op.covers(w, h) {
                list.clear();
            } else if let Some(area) = op.hiding_area() {
                // What it hides entirely is gone (a terminal's scrolled
                // copies, each over the one before).
                let (x1, y1) = (area.0 + area.2 as i32, area.1 + area.3 as i32);
                list.retain(|o| {
                    o.bounds().is_none_or(|(a, b, c, d)| {
                        !(a >= area.0 && b >= area.1 && c <= x1 && d <= y1)
                    })
                });
            } else if matches!(depth, 8 | 32)
                && let Some(area) = op.replaced_area()
            {
                draw::erase(list, area);
            } else if depth == 8
                && matches!(op, Op::Fill { .. } | Op::Image { .. })
                && let Some((x0, y0, x1, y1)) = op.bounds()
            {
                // Alpha alone cannot be laid over what is there.
                draw::erase(list, (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32));
            }
            list.push(op);
        }
        // And what several later things hide together, now and then: it
        // walks the whole list.
        if list.len() % 64 == 0 {
            draw::hide_covered(list);
        }
        if list.len() > MAX_OPS {
            list.drain(..MAX_OPS / 2);
            log::debug!("drawable 0x{drawable:x}: draw list cut");
        }
        if let Some(icon) = tray::icon_of(&state, drawable) {
            if state.windows.get(&icon).is_some_and(|w| w.mapped) {
                self.extra = Some(HostEvent::Tray(icon));
            }
        } else if state.windows.contains_key(&drawable) && state.viewable(drawable) {
            self.damaged = state.toplevel(drawable);
        }
    }

    /// PutImage of part of a drawable: into a picture of all of it, the
    /// last thing drawn there (made, see-through, when there is none). A
    /// frame sent in strips, or only where it changed, stays one image.
    /// `pieces`: areas of the image (x, y, w, h in the drawable), all
    /// copied or none (through a GC's clip rectangles, each a piece).
    fn put_into_canvas(
        &mut self,
        drawable: u32,
        image: (i32, i32, u32, u32),
        pieces: &[(i32, i32, u32, u32)],
        bgra: &[u8],
    ) -> bool {
        let id = self.shared.bitmaps.fetch_add(1, Ordering::Relaxed);
        let mut state = self.shared.state();
        let (list, dw, dh) = if let Some(win) = state.windows.get_mut(&drawable) {
            let (dw, dh) = (win.w as u32, win.h as u32);
            (&mut win.ops, dw, dh)
        } else if let Some(pixmap) = state.pixmaps.get_mut(&drawable) {
            let (dw, dh) = (pixmap.w as u32, pixmap.h as u32);
            (pixmap.list(), dw, dh)
        } else {
            return false;
        };
        let (ix, iy, iw, _) = image;
        // What falls outside is not drawn. Mesa's software GL sends its
        // frames in strips a little wider than the window: kept as images
        // of their own, thousands of them piled up.
        let pieces: Vec<(i32, i32, u32, u32)> = pieces
            .iter()
            .filter_map(|&piece| draw::intersect(piece, (0, 0, dw, dh)))
            .collect();
        if pieces.is_empty() {
            return true;
        }
        if pieces.iter().any(|&(_, _, w, h)| (w, h) == (dw, dh)) {
            // All of it: an image of its own.
            return false;
        }
        let canvas = matches!(
            list.last(),
            Some(Op::Image { x: 0, y: 0, bitmap }) if (bitmap.width, bitmap.height) == (dw, dh)
        );
        if !canvas {
            list.push(Op::Image {
                x: 0,
                y: 0,
                bitmap: Arc::new(Bitmap {
                    id,
                    width: dw,
                    height: dh,
                    bgra: vec![0; dw as usize * dh as usize * 4],
                }),
            });
        }
        let Some(Op::Image { bitmap, .. }) = list.last_mut() else {
            return false;
        };
        // Copied when the host still shows the old one; a new id either
        // way, so the host makes a new texture.
        let bitmap = Arc::make_mut(bitmap);
        bitmap.id = id;
        let stride = dw as usize * 4;
        let source = iw as usize * 4;
        for &(x, y, w, h) in &pieces {
            let row = w as usize * 4;
            for i in 0..h as usize {
                let from = (y - iy) as usize * source + i * source + (x - ix) as usize * 4;
                let Some(line) = bgra.get(from..from + row) else {
                    break;
                };
                let at = (y as usize + i) * stride + x as usize * 4;
                bitmap.bgra[at..at + row].copy_from_slice(line);
            }
        }
        if state.windows.contains_key(&drawable) && state.viewable(drawable) {
            self.damaged = state.toplevel(drawable);
        }
        true
    }

    /// The width of text in a font (Unicode past Latin-1 is measured by
    /// the host).
    fn text_width(&self, font: FontSpec, text: &str) -> i32 {
        if text.chars().all(|c| (c as u32) < 256) {
            let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
            return self.metrics(font).width(&bytes);
        }
        match self.shared.fonts.get() {
            Some(fonts) => fonts.width(&font, text),
            None => (text.chars().count() as f32 * font.size as f32 * 0.6) as i32,
        }
    }

    fn gc(&self, id: u32) -> Option<Gc> {
        self.shared.state().gcs.get(&id).cloned()
    }

    fn font_of(&self, gc: &Gc) -> FontSpec {
        let state = self.shared.state();
        gc.font
            .and_then(|f| state.fonts.get(&f))
            .map(|(_, spec, _)| *spec)
            .unwrap_or_default()
    }

    fn metrics(&self, font: FontSpec) -> Arc<FontMetrics> {
        let mut state = self.shared.state();
        self.shared.metrics(&mut state, font)
    }

    /// A font id or a GC id (QueryFont, QueryTextExtents take either).
    fn font_or_gc(&self, id: u32) -> Option<FontSpec> {
        let state = self.shared.state();
        if let Some((_, spec, _)) = state.fonts.get(&id) {
            return Some(*spec);
        }
        let gc = state.gcs.get(&id)?;
        Some(
            gc.font
                .and_then(|f| state.fonts.get(&f))
                .map(|(_, s, _)| *s)
                .unwrap_or_default(),
        )
    }
}

fn request(ctx: &mut Ctx, major: u8, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let shared = ctx.shared;
    let native = &shared.native;
    let seq = ctx.seq;
    let screen = native.screen();
    match major {
        // CreateWindow
        1 => {
            let depth = minor;
            let id = r.u32();
            let parent = r.u32();
            let (x, y, w, h, border) = (r.i16(), r.i16(), r.u16(), r.u16(), r.u16());
            let _class = r.u16();
            let visual = r.u32();
            let mask = r.u32();
            let values = window_values(&mut r, mask);
            let mut state = shared.state();
            if parent != ROOT && !state.windows.contains_key(&parent) {
                return ctx.error(BAD_WINDOW, parent, major, minor);
            }
            let parent_argb = state.windows.get(&parent).is_some_and(|p| p.argb);
            let argb = depth == 32 || visual == VISUAL32 || (depth == 0 && parent_argb);
            let mut masks = HashMap::new();
            if let Some(m) = values.events {
                masks.insert(ctx.client, m);
            }
            state.next_order += 1;
            let order = state.next_order;
            state.windows.insert(
                id,
                ClientWindow {
                    owner: ctx.client,
                    parent,
                    x,
                    y,
                    w: w.max(1),
                    h: h.max(1),
                    border,
                    mapped: false,
                    override_redirect: values.override_redirect.unwrap_or(false),
                    lowered: false,
                    background: values
                        .background
                        .map(|p| x_color(p, if argb { 32 } else { 24 })),
                    argb,
                    cursor: values.cursor.filter(|&c| c != 0),
                    masks,
                    xi_masks: HashMap::new(),
                    order,
                    ops: Vec::new(),
                },
            );
            None
        }
        // ChangeWindowAttributes
        2 => {
            let id = r.u32();
            let mask = r.u32();
            let values = window_values(&mut r, mask);
            let mut state = shared.state();
            if id == ROOT {
                if let Some(m) = values.events {
                    state.root_masks.insert(ctx.client, m);
                }
                return None;
            }
            // Native windows: nothing to change.
            let w = state.windows.get_mut(&id)?;
            if let Some(bg) = values.background {
                w.background = Some(x_color(bg, w.depth()));
            }
            if let Some(o) = values.override_redirect {
                w.override_redirect = o;
            }
            if let Some(m) = values.events {
                w.masks.insert(ctx.client, m);
            }
            if let Some(c) = values.cursor {
                let w = state.windows.get_mut(&id).expect("looked up above");
                w.cursor = (c != 0).then_some(c);
                if let Some(top) = state.update_cursor() {
                    ctx.damaged = Some(top);
                }
            }
            None
        }
        // GetWindowAttributes
        3 => {
            let id = r.u32();
            let argb = shared.state().windows.get(&id).is_some_and(|w| w.argb);
            let (map_state, override_redirect, yours, all) = match ctx.target(id) {
                None => return ctx.error(BAD_WINDOW, id, major, minor),
                Some(Target::Root) => {
                    let state = shared.state();
                    let all = state.root_masks.values().fold(0, |a, m| a | m);
                    let yours = state.root_masks.get(&ctx.client).copied().unwrap_or(0);
                    (2, 0, yours, all)
                }
                Some(Target::Native(w)) => (if w.minimized { 0 } else { 2 }, 0, 0, 0),
                Some(Target::Client(id)) => {
                    let state = shared.state();
                    let w = &state.windows[&id];
                    let map_state = match (w.mapped, state.viewable(id)) {
                        (false, _) => 0,
                        (true, true) => 2,
                        (true, false) => 1,
                    };
                    let all = w.masks.values().fold(0, |a, m| a | m);
                    let yours = w.masks.get(&ctx.client).copied().unwrap_or(0);
                    (map_state, w.override_redirect as u8, yours, all)
                }
            };
            let mut b = Out::default();
            b.u32(if argb { VISUAL32 } else { VISUAL })
                .u16(1) // InputOutput
                .u8(0) // bit gravity
                .u8(1) // win gravity: NorthWest
                .u32(0)
                .u32(0)
                .u8(0) // save under
                .u8(1) // map is installed
                .u8(map_state)
                .u8(override_redirect)
                .u32(COLORMAP)
                .u32(all)
                .u32(yours)
                .u16(0)
                .zeros(2);
            Some(reply(seq, 0, b.0))
        }
        // DestroyWindow / DestroySubwindows: only clients' own windows.
        4 | 5 => {
            let id = r.u32();
            let mut hosts = Vec::new();
            {
                let mut state = shared.state();
                let mut pending = if major == 4 {
                    vec![id]
                } else {
                    state.children(id)
                };
                let mut destroyed = Vec::new();
                while let Some(id) = pending.pop() {
                    if state.windows.contains_key(&id) {
                        pending.extend(state.children(id));
                        destroyed.push(id);
                    }
                }
                // Children first, as X does.
                for &id in destroyed.iter().rev() {
                    structure_event(
                        &state,
                        id,
                        |event| {
                            let mut e = Out::default();
                            e.u8(DESTROY_NOTIFY)
                                .u8(0)
                                .u16(0)
                                .u32(event)
                                .u32(id)
                                .zeros(20);
                            e.0.try_into().expect("32 bytes")
                        },
                        &mut ctx.out,
                    );
                }
                let top = state.toplevel(id);
                for id in destroyed {
                    if let Some(w) = state.windows.remove(&id)
                        && w.parent == ROOT
                        && w.mapped
                    {
                        hosts.push(id);
                    }
                    state.properties.retain(|(w, _), _| *w != id);
                    if state.hovered == Some(id) {
                        state.hovered = None;
                    }
                    if state.focus == Some(id) {
                        state.focus = None;
                    }
                    if state.pointer_grab.is_some_and(|(w, ..)| w == id) {
                        state.pointer_grab = None;
                    }
                    if state.keyboard_grab.is_some_and(|(w, _)| w == id) {
                        state.keyboard_grab = None;
                    }
                    state.handles.remove(&id);
                    state.shapes.remove(&id);
                }
                if let Some(top) = top
                    && state.windows.contains_key(&top)
                {
                    ctx.damaged = Some(top);
                }
                {
                    let State {
                        dockapps, windows, ..
                    } = &mut *state;
                    dockapps.retain(|icon, leader| {
                        windows.contains_key(icon) && windows.contains_key(leader)
                    });
                }
                hosts.extend(tray::take_dead(&mut state));
                shape::forget_dead(&mut state);
                grabs::forget(&mut state, None);
            }
            for id in hosts {
                shared.host(HostEvent::Destroyed(id));
            }
            None
        }
        // MapWindow / UnmapWindow
        8 | 10 => {
            let id = r.u32();
            let map = major == 8;
            match ctx.target(id) {
                Some(Target::Native(w)) => {
                    native.act(w.id, if map { Action::Show } else { Action::Minimize })
                }
                Some(Target::Client(id)) => {
                    let mut state = shared.state();
                    let w = state.windows.get_mut(&id).expect("checked");
                    if w.mapped == map {
                        // Minimized, it stays mapped for its client: this
                        // brings it back.
                        let handle = state.handles.get(&id).copied().filter(|_| map);
                        drop(state);
                        if let Some(handle) = handle
                            && native.window(handle).is_some_and(|w| w.minimized)
                        {
                            native.act(handle, Action::Show);
                        }
                        return None;
                    }
                    w.mapped = map;
                    let (top_level, over) = (w.parent == ROOT, w.override_redirect);
                    structure_event(
                        &state,
                        id,
                        |event| {
                            let mut e = Out::default();
                            e.u8(if map { MAP_NOTIFY } else { UNMAP_NOTIFY })
                                .u8(0)
                                .u16(0)
                                .u32(event)
                                .u32(id)
                                .u8(if map { over as u8 } else { 0 })
                                .zeros(19);
                            e.0.try_into().expect("32 bytes")
                        },
                        &mut ctx.out,
                    );
                    if map {
                        expose_tree(&state, id, &mut ctx.out);
                    }
                    if state.tray.contains_key(&id) {
                        let show = map && tray::wants_mapped(&state, id);
                        if let Some(w) = state.windows.get_mut(&id) {
                            w.mapped = show;
                        }
                        state.tray.insert(id, show);
                        drop(state);
                        ctx.extra = Some(tray::note(id, show));
                        return None;
                    }
                    if top_level && map && !over {
                        if let Some(icon) = dockapp::shown_window(&state, id) {
                            // A dockapp: its icon window is shown (as a
                            // widget), the leader never is.
                            state.dockapps.insert(icon, id);
                            if let Some(w) = state.windows.get_mut(&icon)
                                && !w.mapped
                            {
                                w.mapped = true;
                                map_notify(&state, icon, &mut ctx.out);
                                expose_tree(&state, icon, &mut ctx.out);
                            }
                            drop(state);
                            shared.host(HostEvent::DockApp(icon));
                            return None;
                        }
                        if state.dockapps.contains_key(&id)
                            || dockapp::leader_of_icon(&state, id).is_some()
                        {
                            // An icon window its client mapped itself: it
                            // is shown when its leader is.
                            return None;
                        }
                    }
                    if top_level && map && desktop::is_desktop(&state, id) {
                        drop(state);
                        ctx.extra = Some(HostEvent::Desktop(id));
                        return None;
                    }
                    if top_level {
                        drop(state);
                        shared.host(if map {
                            HostEvent::Mapped(id)
                        } else {
                            HostEvent::Unmapped(id)
                        });
                    } else if let Some(top) = state.toplevel(id) {
                        ctx.damaged = Some(top);
                    }
                }
                Some(Target::Root) => {}
                None => return ctx.error(BAD_WINDOW, id, major, minor),
            }
            None
        }
        // MapSubwindows
        9 => {
            let id = r.u32();
            let mut state = shared.state();
            for child in state.children(id) {
                if let Some(w) = state.windows.get_mut(&child) {
                    w.mapped = true;
                }
            }
            if state.viewable(id) {
                expose_tree(&state, id, &mut ctx.out);
                ctx.damaged = state.toplevel(id);
            }
            None
        }
        // ConfigureWindow
        12 => {
            let id = r.u32();
            let mask = r.u16();
            r.skip(2);
            let mut values = [None::<u32>; 7];
            for (bit, value) in values.iter_mut().enumerate() {
                if mask & (1 << bit) != 0 {
                    *value = Some(r.u32());
                }
            }
            let [x, y, w, h, border, sibling, stack] = values;
            match ctx.target(id) {
                Some(Target::Native(win)) => {
                    if x.is_some() || y.is_some() || w.is_some() || h.is_some() {
                        native.act(
                            win.id,
                            Action::Configure {
                                x: x.map(|v| v as i32 as i16 as i32 + screen.x),
                                y: y.map(|v| v as i32 as i16 as i32 + screen.y),
                                w: w.map(|v| v & 0xffff),
                                h: h.map(|v| v & 0xffff),
                            },
                        );
                    }
                    if stack == Some(0) {
                        native.act(win.id, Action::Raise);
                    }
                }
                Some(Target::Client(id)) => {
                    // Under one window: the platform's order.
                    let under = (sibling.filter(|_| stack == Some(1)))
                        .and_then(|sibling| ctx.target(sibling));
                    let mut state = shared.state();
                    let under = under.and_then(|target| match target {
                        Target::Native(win) => Some(win.id),
                        Target::Client(id) => state.handles.get(&id).copied(),
                        Target::Root => None,
                    });
                    state.next_order += 1;
                    let order = state.next_order;
                    // Below: under every sibling.
                    let bottom = (stack == Some(1)).then(|| {
                        let parent = state.windows[&id].parent;
                        state
                            .windows
                            .values()
                            .filter(|w| w.parent == parent)
                            .map(|w| w.order)
                            .min()
                            .unwrap_or(0)
                            .saturating_sub(1)
                    });
                    let window = state.windows.get_mut(&id).expect("checked");
                    let (old_w, old_h) = (window.w, window.h);
                    if let Some(v) = x {
                        window.x = v as i16;
                    }
                    if let Some(v) = y {
                        window.y = v as i16;
                    }
                    if let Some(v) = w {
                        window.w = (v as u16).max(1);
                    }
                    if let Some(v) = h {
                        window.h = (v as u16).max(1);
                    }
                    if let Some(v) = border {
                        window.border = v as u16;
                    }
                    if stack == Some(0) {
                        window.order = order;
                    }
                    if let Some(bottom) = bottom {
                        window.order = bottom;
                    }
                    let restack = window.override_redirect
                        && window.parent == ROOT
                        && (under.is_some() || (stack == Some(0) && window.lowered));
                    if restack {
                        window.lowered = under.is_some();
                    }
                    let (top_level, mapped) = (window.parent == ROOT, window.mapped);
                    let resized = (window.w, window.h) != (old_w, old_h);
                    let place = (window.x as i32, window.y as i32);
                    // Frameless top-levels go where they ask, at once.
                    let moving =
                        top_level && window.override_redirect && (x.is_some() || y.is_some());
                    configure_notify(&state, id, &mut ctx.out);
                    if resized && mapped {
                        expose_tree(&state, id, &mut ctx.out);
                    }
                    let handle = state.handles.get(&id).copied();
                    if moving {
                        state.positions.insert(id, place);
                    }
                    if top_level && mapped && resized {
                        drop(state);
                        shared.host(HostEvent::Configured(id));
                    } else if state.viewable(id) {
                        ctx.damaged = state.toplevel(id);
                        drop(state);
                    } else {
                        drop(state);
                    }
                    if restack && let Some(handle) = handle {
                        native.stack_own(handle, under);
                    }
                    if moving && let Some(handle) = handle {
                        native.place_own(handle, place.0 + screen.x, place.1 + screen.y);
                    }
                }
                Some(Target::Root) => {}
                None => return ctx.error(BAD_WINDOW, id, major, minor),
            }
            None
        }
        // GetGeometry
        14 => {
            let id = r.u32();
            let pixmap = shared.state().pixmaps.get(&id).map(|p| (p.w, p.h, p.depth));
            if let Some((w, h, depth)) = pixmap {
                let mut b = Out::default();
                b.u32(ROOT).i16(0).i16(0).u16(w).u16(h).u16(0);
                return Some(reply(seq, depth, b.0));
            }
            let depth = if shared.state().windows.get(&id).is_some_and(|w| w.argb) {
                32
            } else {
                24
            };
            let (x, y, w, h, border) = match ctx.target(id) {
                None => return ctx.error(BAD_DRAWABLE, id, major, minor),
                Some(Target::Root) => (0, 0, clamp_u16(screen.w), clamp_u16(screen.h), 0),
                Some(Target::Native(win)) => (
                    clamp16(win.rect.x - screen.x),
                    clamp16(win.rect.y - screen.y),
                    clamp_u16(win.rect.w.max(1)),
                    clamp_u16(win.rect.h.max(1)),
                    0,
                ),
                Some(Target::Client(id)) => {
                    let state = shared.state();
                    let w = &state.windows[&id];
                    let (x, y) = match state.positions.get(&id) {
                        Some(&(x, y)) if w.parent == ROOT => (clamp16(x), clamp16(y)),
                        _ => (w.x, w.y),
                    };
                    (x, y, w.w, w.h, w.border)
                }
            };
            let mut b = Out::default();
            b.u32(ROOT).i16(x).i16(y).u16(w).u16(h).u16(border);
            Some(reply(seq, depth, b.0))
        }
        // QueryTree
        15 => {
            let id = r.u32();
            let (parent, children) = match ctx.target(id) {
                None => return ctx.error(BAD_WINDOW, id, major, minor),
                Some(Target::Root) => {
                    let windows = native.windows();
                    let mut state = shared.state();
                    let clients = state.children(ROOT);
                    let mut children: Vec<u32> = windows
                        .iter()
                        .filter_map(|w| state.listed_id(w))
                        .filter(|id| !clients.contains(id))
                        .collect();
                    children.extend(clients);
                    (0, children)
                }
                Some(Target::Native(_)) => (ROOT, Vec::new()),
                Some(Target::Client(id)) => {
                    let state = shared.state();
                    (state.windows[&id].parent, state.children(id))
                }
            };
            let mut b = Out::default();
            b.u32(ROOT).u32(parent).u16(children.len() as u16).zeros(14);
            for child in children {
                b.u32(child);
            }
            Some(reply(seq, 0, b.0))
        }
        // InternAtom
        16 => {
            let only_if_exists = minor != 0;
            let len = r.u16() as usize;
            r.skip(2);
            let name = String::from_utf8_lossy(r.bytes(len)).into_owned();
            let mut state = shared.state();
            let atom = if only_if_exists {
                state.atoms.find(&name).unwrap_or(0)
            } else {
                state.atoms.intern(&name)
            };
            let mut b = Out::default();
            b.u32(atom);
            Some(reply(seq, 0, b.0))
        }
        // GetAtomName
        17 => {
            let atom = r.u32();
            let state = shared.state();
            let Some(name) = state.atoms.name(atom) else {
                return ctx.error(BAD_ATOM, atom, major, minor);
            };
            let mut b = Out::default();
            b.u16(name.len() as u16).zeros(22).bytes(name.as_bytes());
            Some(reply(seq, 0, b.0))
        }
        // ChangeProperty
        18 => {
            let mode = minor;
            let (window, property, kind) = (r.u32(), r.u32(), r.u32());
            let format = r.u8();
            r.skip(3);
            let count = r.u32() as usize;
            let data = r.bytes(count * (format as usize / 8)).to_vec();
            // Where a native window is restored from is for the platform.
            if (mode, kind, format, count) == (0, ATOM_CARDINAL, 32, 4)
                && let Some(id) = icon_geometry_of(shared, window, property)
                && let [Some(x), Some(y), Some(w), Some(h)] = [0, 4, 8, 12].map(|at| {
                    let word = data.get(at..at + 4)?;
                    Some(u32::from_le_bytes(word.try_into().ok()?))
                })
                && native.set_icon_geometry(id, Some([x, y, w, h]))
            {
                let mut state = shared.state();
                state.properties.remove(&(window, property));
                property_notify(&state, window, property, 0, shared.time(), &mut ctx.out);
                return None;
            }
            let (title, retyped) = {
                let mut state = shared.state();
                let was_desktop = desktop::is_desktop(&state, window);
                let entry = state.properties.entry((window, property)).or_insert((
                    kind,
                    format,
                    Vec::new(),
                ));
                match mode {
                    0 => *entry = (kind, format, data),
                    1 => entry.2.splice(0..0, data).for_each(drop),
                    _ => entry.2.extend(data),
                }
                property_notify(&state, window, property, 0, shared.time(), &mut ctx.out);
                let name = state.atoms.name(property).unwrap_or_default();
                let title = (name == "WM_NAME" || name == "_NET_WM_NAME")
                    && state
                        .windows
                        .get(&window)
                        .is_some_and(|w| w.parent == ROOT && w.mapped);
                let now_desktop = desktop::is_desktop(&state, window);
                let retyped = (was_desktop != now_desktop
                    && state
                        .windows
                        .get(&window)
                        .is_some_and(|w| w.parent == ROOT && w.mapped))
                .then_some(now_desktop);
                (title, retyped)
            };
            if title {
                shared.host(HostEvent::Title(window));
            }
            if let Some(now) = retyped {
                // Of the desktop now, or no longer: taken from where it
                // was shown, then shown as what it is.
                shared.host(HostEvent::Unmapped(window));
                shared.host(if now {
                    HostEvent::Desktop(window)
                } else {
                    HostEvent::Mapped(window)
                });
            }
            // Named first: `apply_*` lock the state again.
            let name = shared.state().atoms.name(property).map(str::to_owned);
            match name.as_deref() {
                Some("_NET_WM_ICON") => shared.apply_icon(window),
                Some("WM_CLASS") => {
                    shared.apply_class(window);
                    shared.host(HostEvent::Title(window));
                }
                Some("_XEMBED_INFO") => {
                    let show = {
                        let mut state = shared.state();
                        if !state.tray.contains_key(&window) {
                            None
                        } else {
                            let show = tray::wants_mapped(&state, window);
                            if let Some(slot) = state.tray.get_mut(&window) {
                                *slot = show;
                            }
                            if let Some(w) = state.windows.get_mut(&window) {
                                w.mapped = show;
                            }
                            Some(show)
                        }
                    };
                    if let Some(show) = show {
                        shared.host(tray::note(window, show));
                    }
                }
                _ => {}
            }
            if window == SERVER_WINDOW && name.as_deref() == Some("_PAW_CLIPBOARD") {
                // An X client's CLIPBOARD, sent to us: to the host.
                let text = shared
                    .state()
                    .properties
                    .remove(&(window, property))
                    .map(|(_, _, data)| String::from_utf8_lossy(&data).into_owned());
                if let Some(text) = text {
                    native.set_clipboard_text(&text);
                }
            }
            None
        }
        // DeleteProperty
        19 => {
            let (window, property) = (r.u32(), r.u32());
            delete_property(ctx, window, property);
            None
        }
        // GetProperty
        20 => {
            let (window, property, kind) = (r.u32(), r.u32(), r.u32());
            let (offset, length) = (r.u32() as usize, r.u32() as usize);
            let Some(target) = ctx.target(window) else {
                return ctx.error(BAD_WINDOW, window, major, minor);
            };
            let value = property_of(shared, &target, window, property);
            let whole = value.as_ref().is_some_and(|(actual, _, data)| {
                (kind == 0 || kind == *actual) && offset * 4 + length * 4 >= data.len()
            });
            // Delete: once all of it is read.
            if minor != 0 && whole {
                delete_property(ctx, window, property);
            }
            Some(get_property(seq, value, kind, offset, length, major, minor))
        }
        // ListProperties
        21 => {
            let window = r.u32();
            let Some(target) = ctx.target(window) else {
                return ctx.error(BAD_WINDOW, window, major, minor);
            };
            let mut atoms = generated_atoms(shared, &target);
            let state = shared.state();
            let stored = state.properties.keys().filter(|(w, _)| *w == window);
            for &(_, atom) in stored {
                if !atoms.contains(&atom) {
                    atoms.push(atom);
                }
            }
            let mut b = Out::default();
            b.u16(atoms.len() as u16).zeros(22);
            for atom in atoms {
                b.u32(atom);
            }
            Some(reply(seq, 0, b.0))
        }
        // SetSelectionOwner
        22 => {
            let (owner, selection) = (r.u32(), r.u32());
            let time = shared.time();
            let mut state = shared.state();
            let previous = if owner == 0 {
                state.selections.remove(&selection)
            } else {
                state.selections.insert(selection, (owner, ctx.client))
            };
            if let Some((old, old_client)) = previous
                && (old, old_client) != (owner, ctx.client)
            {
                let mut e = Out::default();
                e.u8(SELECTION_CLEAR)
                    .u8(0)
                    .u16(0)
                    .u32(time)
                    .u32(old)
                    .u32(selection)
                    .zeros(16);
                ctx.out.push((old_client, e.0));
            }
            // The CLIPBOARD to the host: ask the new owner for its text.
            if owner != 0 && state.atoms.name(selection) == Some("CLIPBOARD") {
                let utf8 = state.atoms.intern("UTF8_STRING");
                let into = state.atoms.intern("_PAW_CLIPBOARD");
                ctx.out.push((
                    ctx.client,
                    selection_request(time, owner, SERVER_WINDOW, selection, utf8, into).into(),
                ));
            }
            None
        }
        // GetSelectionOwner: the compositor's selection is ours (ARGB
        // windows are see-through here).
        23 => {
            let selection = r.u32();
            let state = shared.state();
            let owner = match state.selections.get(&selection) {
                Some(&(window, _)) => window,
                None if state.atoms.name(selection) == Some("_NET_WM_CM_S0") => SERVER_WINDOW,
                None => 0,
            };
            let mut b = Out::default();
            b.u32(owner);
            Some(reply(seq, 0, b.0))
        }
        // ConvertSelection: to its owner; with no owner, the host's
        // clipboard answers for CLIPBOARD and PRIMARY.
        24 => {
            let (requestor, selection, target, property) = (r.u32(), r.u32(), r.u32(), r.u32());
            // The answer has the request's own time: Xt (xterm) passes over
            // one with another.
            let (time, now) = (r.u32(), shared.time());
            let mut state = shared.state();
            if let Some(&(owner, client)) = state.selections.get(&selection) {
                ctx.out.push((
                    client,
                    selection_request(time, owner, requestor, selection, target, property).into(),
                ));
                return None;
            }
            let name = state.atoms.name(target).unwrap_or_default().to_string();
            let host = matches!(state.atoms.name(selection), Some("CLIPBOARD" | "PRIMARY"));
            let property = if property == 0 { target } else { property };
            let value = if !host {
                None
            } else if name == "TARGETS" {
                let list: Vec<u32> = ["TARGETS", "UTF8_STRING", "STRING", "TEXT"]
                    .iter()
                    .map(|n| state.atoms.intern(n))
                    .collect();
                Some((
                    ATOM_ATOM,
                    list.iter().flat_map(|a| a.to_le_bytes()).collect(),
                ))
            } else if matches!(name.as_str(), "UTF8_STRING" | "STRING" | "TEXT") {
                drop(state);
                let text = native.clipboard_text();
                state = shared.state();
                text.map(|t| {
                    if name == "STRING" {
                        let latin1 = t
                            .chars()
                            .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' });
                        (ATOM_STRING, latin1.collect())
                    } else {
                        (state.atoms.intern("UTF8_STRING"), t.into_bytes())
                    }
                })
            } else {
                None
            };
            let stored = value.map(|(kind, data)| {
                let format = if kind == ATOM_ATOM { 32 } else { 8 };
                state
                    .properties
                    .insert((requestor, property), (kind, format, data));
                property_notify(&state, requestor, property, 0, now, &mut ctx.out);
            });
            let mut e = Out::default();
            e.u8(SELECTION_NOTIFY)
                .u8(0)
                .u16(0)
                .u32(time)
                .u32(requestor)
                .u32(selection)
                .u32(target)
                .u32(if stored.is_some() { property } else { 0 })
                .zeros(8);
            let owner = state.windows.get(&requestor).map(|w| w.owner);
            ctx.out.extend(owner.map(|o| (o, e.0)));
            None
        }
        // SendEvent: to the clients listening on the window for the mask
        // (up the tree when asked), or to its owner when the mask is empty.
        25 => {
            let propagate_up = minor != 0;
            let destination = r.u32();
            let mask = r.u32();
            let mut event: [u8; 32] = r.bytes(32).try_into().ok()?;
            event[0] |= 0x80; // sent by a client
            if let Some((icon, shown)) = {
                let mut state = shared.state();
                tray::dock_request(&mut state, destination, &event, &mut ctx.out, shared.time())
            } {
                if shown {
                    ctx.extra = Some(HostEvent::Tray(icon));
                }
                return None;
            }
            if destination == ROOT {
                iconify(shared, &event);
                desktops::message(shared, &event, &mut ctx.out);
            }
            let state = shared.state();
            let mut window = match destination {
                // PointerWindow, InputFocus: the window under the pointer.
                0 | 1 => state.hovered.unwrap_or(ROOT),
                id => id,
            };
            if mask == 0 {
                let owner = state.windows.get(&window).map(|w| w.owner);
                ctx.out.extend(owner.map(|o| (o, event.into())));
                return None;
            }
            for _ in 0..64 {
                let masks = if window == ROOT {
                    Some(&state.root_masks)
                } else {
                    state.windows.get(&window).map(|w| &w.masks)
                };
                let listening: Vec<u32> = masks
                    .into_iter()
                    .flatten()
                    .filter(|(_, m)| **m & mask != 0)
                    .map(|(&c, _)| c)
                    .collect();
                if !listening.is_empty() || !propagate_up || window == ROOT {
                    ctx.out
                        .extend(listening.into_iter().map(|c| (c, event.into())));
                    break;
                }
                window = state.windows.get(&window).map_or(ROOT, |w| w.parent);
            }
            None
        }
        // GrabPointer: pointer events go to the window, with its cursor.
        26 => {
            let window = r.u32();
            let mask = r.u16() as u32;
            let (_pointer_mode, _keyboard_mode) = (r.u8(), r.u8());
            let _confine = r.u32();
            let cursor = r.u32();
            let mut state = shared.state();
            let shape = state.cursors.get(&cursor).copied();
            if state.windows.contains_key(&window) {
                state.pointer_grab = Some((window, ctx.client, mask, shape));
                if let Some(top) = state.update_cursor() {
                    ctx.damaged = Some(top);
                }
            }
            Some(reply(seq, 0, vec![0; 24]))
        }
        // UngrabPointer
        27 => {
            let mut state = shared.state();
            if state.pointer_grab.is_some_and(|(_, c, ..)| c == ctx.client) {
                state.pointer_grab = None;
                if let Some(top) = state.update_cursor() {
                    ctx.damaged = Some(top);
                }
            }
            None
        }
        // GrabKeyboard: keys go to the window; its top-level gets the
        // host's keyboard (menus and overlays are not focused otherwise).
        31 => {
            let window = r.u32();
            let top = {
                let mut state = shared.state();
                state.windows.contains_key(&window).then(|| {
                    state.keyboard_grab = Some((window, ctx.client));
                    state.xi_key_grab = None;
                    state.toplevel(window)
                })
            };
            if let Some(Some(top)) = top {
                shared.host(HostEvent::Focus(top));
                shared.focus_popup(top, true);
            }
            Some(reply(seq, 0, vec![0; 24]))
        }
        // UngrabKeyboard
        32 => {
            let mut state = shared.state();
            if let Some((window, client)) = state.keyboard_grab
                && client == ctx.client
            {
                state.keyboard_grab = None;
                let top = state.toplevel(window);
                drop(state);
                if let Some(top) = top {
                    shared.focus_popup(top, false);
                }
            }
            None
        }
        // GrabButton: a press of the button with the modifiers inside the
        // window grabs the pointer for it, until the buttons are up.
        28 => {
            let owner_events = minor != 0;
            let window = r.u32();
            let mask = r.u16() as u32;
            let (_pointer_mode, _keyboard_mode) = (r.u8(), r.u8());
            let _confine = r.u32();
            let cursor = r.u32();
            let button = r.u8();
            r.skip(1);
            let modifiers = r.u16();
            let mut state = shared.state();
            if !state.windows.contains_key(&window) {
                drop(state);
                return ctx.error(BAD_WINDOW, window, major, minor);
            }
            let shape = state.cursors.get(&cursor).copied();
            let taken = grabs::grab_button(
                &mut state,
                grabs::ButtonGrab {
                    window,
                    client: ctx.client,
                    button,
                    modifiers,
                    mask,
                    owner_events,
                    cursor: shape,
                },
            );
            drop(state);
            if !taken {
                return ctx.error(BAD_ACCESS, window, major, minor);
            }
            None
        }
        // UngrabButton
        29 => {
            let window = r.u32();
            let modifiers = r.u16();
            grabs::ungrab_button(&mut shared.state(), ctx.client, window, minor, modifiers);
            None
        }
        // GrabKey: a press of the key with the modifiers while the focus is
        // in the window (the root: any of ours) grabs the keyboard for it,
        // until the key is up.
        33 => {
            let owner_events = minor != 0;
            let window = r.u32();
            let modifiers = r.u16();
            let key = r.u8();
            let mut state = shared.state();
            if window != ROOT && !state.windows.contains_key(&window) {
                drop(state);
                return ctx.error(BAD_WINDOW, window, major, minor);
            }
            let taken = grabs::grab_key(
                &mut state,
                grabs::KeyGrab {
                    window,
                    client: ctx.client,
                    key,
                    modifiers,
                    owner_events,
                },
            );
            drop(state);
            if !taken {
                return ctx.error(BAD_ACCESS, window, major, minor);
            }
            None
        }
        // UngrabKey
        34 => {
            let window = r.u32();
            let modifiers = r.u16();
            grabs::ungrab_key(&mut shared.state(), ctx.client, window, minor, modifiers);
            None
        }
        // WarpPointer: to a point of the destination window, or by an
        // offset with none. The host's pointer moves; its motion follows.
        41 => {
            let (_src, dst) = (r.u32(), r.u32());
            r.skip(8);
            let (dx, dy) = (r.i16() as i32, r.i16() as i32);
            let at = if dst == 0 {
                let (px, py) = native.pointer();
                Some((px + dx, py + dy))
            } else {
                origin(shared, dst).map(|(ox, oy)| (ox + dx + screen.x, oy + dy + screen.y))
            };
            if let Some((x, y)) = at {
                native.warp_pointer(x, y);
            }
            None
        }
        // QueryPointer
        38 => {
            let window = r.u32();
            let (px, py) = native.pointer();
            let (rx, ry) = (px - screen.x, py - screen.y);
            let (ox, oy) = origin(shared, window).unwrap_or((0, 0));
            let child = if window == ROOT {
                window_at(shared, px, py)
            } else {
                0
            };
            let buttons = shared.state().buttons | native.buttons();
            let mut b = Out::default();
            b.u32(ROOT)
                .u32(child)
                .i16(clamp16(rx))
                .i16(clamp16(ry))
                .i16(clamp16(rx - ox))
                .i16(clamp16(ry - oy))
                .u16(buttons);
            Some(reply(seq, 1, b.0))
        }
        // TranslateCoordinates
        40 => {
            let (src, dst) = (r.u32(), r.u32());
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let (Some((sx, sy)), Some((dx, dy))) = (origin(shared, src), origin(shared, dst))
            else {
                return ctx.error(BAD_WINDOW, src, major, minor);
            };
            let (rx, ry) = (x + sx, y + sy);
            let child = if dst == ROOT {
                window_at(shared, rx + screen.x, ry + screen.y)
            } else {
                0
            };
            let mut b = Out::default();
            b.u32(child).i16(clamp16(rx - dx)).i16(clamp16(ry - dy));
            Some(reply(seq, 1, b.0))
        }
        // SetInputFocus
        42 => {
            let focus = r.u32();
            match ctx.target(focus) {
                Some(Target::Native(w)) => native.act(w.id, Action::Focus),
                Some(Target::Client(id)) => {
                    let mut state = shared.state();
                    if !state.viewable(id) {
                        return None;
                    }
                    set_focus(&mut state, Some(id), &mut ctx.out);
                    if let Some(top) = state.toplevel(id)
                        && Some(top) != state.active
                    {
                        drop(state);
                        shared.host(HostEvent::Focus(top));
                    }
                }
                _ => {
                    let mut state = shared.state();
                    set_focus(&mut state, None, &mut ctx.out);
                }
            }
            None
        }
        // GetInputFocus
        43 => {
            let ours = {
                let state = shared.state();
                state.active.and(state.focus)
            };
            let focus = ours.unwrap_or_else(|| {
                native
                    .focused()
                    .and_then(|id| native.window(id))
                    .and_then(|w| shared.state().listed_id(&w))
                    .unwrap_or(1) // PointerRoot
            });
            let mut b = Out::default();
            b.u32(focus);
            Some(reply(seq, 1, b.0))
        }
        // QueryKeymap
        44 => Some(reply(seq, 0, vec![0; 32])),
        // OpenFont: any name opens; what it asks for is read from it.
        45 => {
            let fid = r.u32();
            let len = r.u16() as usize;
            r.skip(2);
            let name = String::from_utf8_lossy(r.bytes(len)).into_owned();
            let spec = FontSpec::parse(&name);
            log::debug!("font {name:?} -> {spec:?}");
            let cursor = name.eq_ignore_ascii_case("cursor");
            shared.state().fonts.insert(fid, (ctx.client, spec, cursor));
            None
        }
        // CloseFont
        46 => {
            let fid = r.u32();
            let mut state = shared.state();
            if state
                .fonts
                .remove(&fid)
                .is_some_and(|(_, _, cursor)| cursor)
            {
                // Closed right after making cursors: x11rb's, whose
                // characters are shape indexes (see `glyph_cursors`).
                let made: Vec<(u32, u16)> = state
                    .glyph_cursors
                    .iter()
                    .filter(|(_, (font, _))| *font == fid)
                    .map(|(&id, &(_, index))| (id, index))
                    .collect();
                for (id, index) in made {
                    state.glyph_cursors.remove(&id);
                    let shape = CursorShape::of_glyph(index.saturating_mul(2));
                    state.cursors.insert(id, shape);
                }
            }
            None
        }
        // QueryFont
        47 => {
            let id = r.u32();
            let Some(spec) = ctx.font_or_gc(id) else {
                return ctx.error(BAD_FONT, id, major, minor);
            };
            Some(query_font(seq, &ctx.metrics(spec)))
        }
        // QueryTextExtents
        48 => {
            let odd = minor != 0;
            let id = r.u32();
            let n = (r.left() / 2).saturating_sub(odd as usize);
            let text = text16(r.bytes(n * 2));
            let Some(spec) = ctx.font_or_gc(id) else {
                return ctx.error(BAD_FONT, id, major, minor);
            };
            let m = ctx.metrics(spec);
            let width = ctx.text_width(spec, &text);
            let mut b = Out::default();
            b.i16(m.ascent)
                .i16(m.descent)
                .i16(m.ascent)
                .i16(m.descent)
                .i32(width)
                .i32(0)
                .i32(width);
            Some(reply(seq, 0, b.0))
        }
        // ListFonts: the pattern itself (any name opens).
        49 => {
            let max = r.u16();
            let len = r.u16() as usize;
            let pattern = r.bytes(len).to_vec();
            let mut b = Out::default();
            if max == 0 || pattern.is_empty() {
                b.u16(0).zeros(22);
            } else {
                let name = &pattern[..pattern.len().min(255)];
                b.u16(1).zeros(22).u8(name.len() as u8).bytes(name);
            }
            Some(reply(seq, 0, b.0))
        }
        // CreatePixmap
        53 => {
            let depth = minor;
            let (id, _drawable) = (r.u32(), r.u32());
            let (w, h) = (r.u16().max(1), r.u16().max(1));
            shared.state().pixmaps.insert(
                id,
                Pixmap {
                    owner: ctx.client,
                    w,
                    h,
                    depth,
                    ops: Arc::new(Vec::new()),
                    flat: None,
                    outlined: false,
                },
            );
            None
        }
        // FreePixmap
        54 => {
            let id = r.u32();
            render::free_pixmap(&mut shared.state(), id);
            None
        }
        // CreateGC
        55 => {
            let id = r.u32();
            let _drawable = r.u32();
            let mask = r.u32();
            let mut gc = Gc::new(ctx.client);
            gc_values(&mut r, mask, &mut gc);
            shared.state().gcs.insert(id, gc);
            None
        }
        // ChangeGC
        56 => {
            let id = r.u32();
            let mask = r.u32();
            let mut state = shared.state();
            let Some(gc) = state.gcs.get_mut(&id) else {
                return ctx.error(BAD_GC, id, major, minor);
            };
            gc_values(&mut r, mask, gc);
            None
        }
        // CopyGC
        57 => {
            let (src, dst, _mask) = (r.u32(), r.u32(), r.u32());
            let mut state = shared.state();
            let Some(mut gc) = state.gcs.get(&src).cloned() else {
                return ctx.error(BAD_GC, src, major, minor);
            };
            if let Some(old) = state.gcs.get(&dst) {
                gc.owner = old.owner;
                state.gcs.insert(dst, gc);
            }
            None
        }
        // SetDashes
        58 => {
            let id = r.u32();
            let (_offset, n) = (r.u16(), r.u16() as usize);
            let dashes: Vec<u8> = r.bytes(n).iter().map(|&d| d.max(1)).collect();
            if let Some(gc) = shared.state().gcs.get_mut(&id)
                && !dashes.is_empty()
            {
                gc.dashes = dashes;
            }
            None
        }
        // SetClipRectangles
        59 => {
            let id = r.u32();
            let (x, y) = (r.i16(), r.i16());
            let mut rects = Vec::new();
            while r.left() >= 8 {
                rects.push((r.i16(), r.i16(), r.u16(), r.u16()));
            }
            if let Some(gc) = shared.state().gcs.get_mut(&id) {
                gc.clip_origin = (x, y);
                gc.clip = Some(rects);
            }
            None
        }
        // FreeGC
        60 => {
            let id = r.u32();
            shared.state().gcs.remove(&id);
            None
        }
        // ClearArea: the window's background (0 width/height: to the edge).
        61 => {
            let exposures = minor != 0;
            let id = r.u32();
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let (w, h) = (r.u16() as u32, r.u16() as u32);
            let (ww, wh, background) = {
                let state = shared.state();
                let win = state.windows.get(&id)?;
                (win.w as u32, win.h as u32, win.background)
            };
            let w = if w == 0 {
                ww.saturating_sub(x.max(0) as u32)
            } else {
                w
            };
            let h = if h == 0 {
                wh.saturating_sub(y.max(0) as u32)
            } else {
                h
            };
            let color = background.unwrap_or(0);
            let fill = Op::Fill { x, y, w, h, color };
            if background.is_some() || fill.covers(ww as i32, wh as i32) {
                ctx.draw(id, vec![fill]);
            }
            if exposures {
                let e = expose_event(id, x.max(0) as u16, y.max(0) as u16, w as u16, h as u16);
                listeners(&shared.state(), id, EXPOSURE_MASK, e, &mut ctx.out);
            }
            None
        }
        // PolyPoint
        64 => {
            let relative = minor == 1;
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let ops = read_points(&mut r, relative)
                .into_iter()
                .map(|(x, y)| Op::Fill {
                    x: x as i32,
                    y: y as i32,
                    w: 1,
                    h: 1,
                    color: gc.foreground,
                })
                .collect();
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // PolyLine
        65 => {
            let relative = minor == 1;
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let points = read_points(&mut r, relative)
                .into_iter()
                .map(|(x, y)| (x + 0.5, y + 0.5))
                .collect();
            ctx.draw_gc(drawable, &gc, vec![stroke(&gc, points)]);
            None
        }
        // PolySegment
        66 => {
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let mut ops = Vec::new();
            while r.left() >= 8 {
                let (x1, y1) = (r.i16() as f32 + 0.5, r.i16() as f32 + 0.5);
                let (x2, y2) = (r.i16() as f32 + 0.5, r.i16() as f32 + 0.5);
                ops.push(stroke(&gc, vec![(x1, y1), (x2, y2)]));
            }
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // PolyRectangle
        67 => {
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let mut ops = Vec::new();
            while r.left() >= 8 {
                let (x, y) = (r.i16() as f32 + 0.5, r.i16() as f32 + 0.5);
                let (w, h) = (r.u16() as f32, r.u16() as f32);
                let points = vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h), (x, y)];
                ops.push(stroke(&gc, points));
            }
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // PolyArc / PolyFillArc
        68 | 71 => {
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let mut ops = Vec::new();
            while r.left() >= 12 {
                let (x, y) = (r.i16() as f32, r.i16() as f32);
                let (w, h) = (r.u16() as f32, r.u16() as f32);
                let (start, extent) = (r.i16(), r.i16());
                if major == 68 {
                    let points = draw::arc_points(x + 0.5, y + 0.5, w, h, start, extent);
                    ops.push(stroke(&gc, points));
                } else {
                    let mut points = draw::arc_points(x, y, w, h, start, extent);
                    if gc.arc_mode == 1 && extent.unsigned_abs() < 360 * 64 {
                        points.push((x + w / 2., y + h / 2.));
                    }
                    ops.push(Op::Polygon {
                        points,
                        color: gc.foreground,
                    });
                }
            }
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // FillPoly
        69 => {
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let (_shape, mode) = (r.u8(), r.u8());
            r.skip(2);
            let points = read_points(&mut r, mode == 1);
            ctx.draw_gc(
                drawable,
                &gc,
                vec![Op::Polygon {
                    points,
                    color: gc.foreground,
                }],
            );
            None
        }
        // PolyFillRectangle
        70 => {
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let mut ops = Vec::new();
            while r.left() >= 8 {
                let (x, y) = (r.i16() as i32, r.i16() as i32);
                let (w, h) = (r.u16() as u32, r.u16() as u32);
                ops.push(Op::Fill {
                    x,
                    y,
                    w,
                    h,
                    color: gc.foreground,
                });
            }
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // CopyArea: what the source shows (its list, or the screen's
        // pixels), moved into the destination.
        62 => {
            let (src, dst, gc_id) = (r.u32(), r.u32(), r.u32());
            let (sx, sy) = (r.i16() as i32, r.i16() as i32);
            let (dx, dy) = (r.i16() as i32, r.i16() as i32);
            let (w, h) = (r.u16() as u32, r.u16() as u32);
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            // A source with alpha takes away what it is copied over, so it
            // must not reach past its own edges.
            let (sx, sy, dx, dy, w, h) = {
                let state = shared.state();
                let size = match (state.pixmaps.get(&src), state.windows.get(&src)) {
                    (Some(p), _) if matches!(p.depth, 8 | 32) => Some((p.w as i32, p.h as i32)),
                    (_, Some(win)) if win.argb => Some((win.w as i32, win.h as i32)),
                    _ => None,
                };
                match size {
                    Some((sw, sh)) => {
                        let (x0, y0) = (sx.max(0), sy.max(0));
                        let w = (sx + w as i32).min(sw).saturating_sub(x0).max(0) as u32;
                        let h = (sy + h as i32).min(sh).saturating_sub(y0).max(0) as u32;
                        (x0, y0, dx + x0 - sx, dy + y0 - sy, w, h)
                    }
                    None => (sx, sy, dx, dy, w, h),
                }
            };
            let source = {
                let mut state = shared.state();
                // Only what can show in the copied area (through the GC's
                // clip) is kept, flat.
                let mut area = (sx, sy, w, h);
                if let Some(rects) = &gc.clip {
                    let (ox, oy) = (gc.clip_origin.0 as i32, gc.clip_origin.1 as i32);
                    let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
                    for &(cx, cy, cw, ch) in rects {
                        // In the source's coordinates.
                        let (cx, cy) = (cx as i32 + ox - dx + sx, cy as i32 + oy - dy + sy);
                        x0 = x0.min(cx);
                        y0 = y0.min(cy);
                        x1 = x1.max(cx + cw as i32);
                        y1 = y1.max(cy + ch as i32);
                    }
                    let (ax0, ay0) = (x0.max(sx), y0.max(sy));
                    let (ax1, ay1) = (x1.min(sx + w as i32), y1.min(sy + h as i32));
                    area = (
                        ax0,
                        ay0,
                        (ax1 - ax0).max(0) as u32,
                        (ay1 - ay0).max(0) as u32,
                    );
                }
                let visible = |ops: &[Op]| draw::flatten(ops, area);
                if let Some(p) = state.pixmaps.get_mut(&src).filter(|p| p.outlined) {
                    // To the core protocol it is square.
                    let mut bitmap = Bitmap::clone(&p.flat());
                    bitmap.id = draw::new_id();
                    bitmap.bgra = render::opaque(bitmap.bgra);
                    let (x, y, bitmap) = (0, 0, Arc::new(bitmap));
                    let ops = [Op::Image { x, y, bitmap }];
                    Some((Some(0xff00_0000), Arc::new(visible(&ops))))
                } else if let Some(p) = state.pixmaps.get(&src) {
                    // A pixmap without alpha has every pixel (black where
                    // nothing was drawn): what it copies over is hidden.
                    let background = (!matches!(p.depth, 8 | 32)).then_some(0xff00_0000);
                    Some((background, Arc::new(visible(&p.ops))))
                } else {
                    state
                        .windows
                        .get(&src)
                        .map(|win| (win.background, Arc::new(visible(&win.ops))))
                }
            };
            let op = match source {
                Some((background, ops)) => Op::Copy {
                    background,
                    ops,
                    from: (sx, sy),
                    to: (dx, dy),
                    size: (w, h),
                },
                // The screen or a native window: its pixels.
                None => {
                    let pixels = match ctx.target(src) {
                        Some(Target::Root) => native.capture(
                            None,
                            Rect {
                                x: sx + screen.x,
                                y: sy + screen.y,
                                w,
                                h,
                            },
                        ),
                        Some(Target::Native(win)) => {
                            let taken = native.capture(Some(win.id), Rect { x: sx, y: sy, w, h });
                            if taken.is_none() {
                                // Out of sight, where the platform keeps no
                                // picture then: told, or it would be black.
                                return ctx.error(BAD_MATCH, src, major, minor);
                            }
                            taken
                        }
                        _ => return ctx.error(BAD_DRAWABLE, src, major, minor),
                    };
                    let mut bgra = pixels?;
                    // All of a window as all of a pixmap keeps its outline.
                    let all = gc.clip.is_none()
                        && gc.function != 6
                        && matches!(ctx.target(src), Some(Target::Native(win))
                            if (sx, sy, w, h) == (0, 0, win.rect.w, win.rect.h));
                    let outlined = native.outlines()
                        && all
                        && bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 255);
                    let mut state = shared.state();
                    let to = state.pixmaps.get_mut(&dst).filter(|p| {
                        outlined
                            && p.depth == 24
                            && (dx, dy, w, h) == (0, 0, p.w as u32, p.h as u32)
                    });
                    if let Some(pixmap) = to {
                        pixmap.list().clear();
                        pixmap.outlined = true;
                    } else {
                        bgra = render::opaque(bgra);
                    }
                    drop(state);
                    Op::Image {
                        x: dx,
                        y: dy,
                        bitmap: Arc::new(Bitmap {
                            id: shared.bitmaps.fetch_add(1, Ordering::Relaxed),
                            width: w,
                            height: h,
                            bgra,
                        }),
                    }
                }
            };
            ctx.draw_gc(dst, &gc, vec![op]);
            if gc.exposures {
                // Nothing of the source was hidden: no GraphicsExpose.
                let mut e = Out::default();
                e.u8(NO_EXPOSE)
                    .u8(0)
                    .u16(0)
                    .u32(dst)
                    .u16(0)
                    .u8(major)
                    .zeros(21);
                ctx.out.push((ctx.client, e.0));
            }
            None
        }
        // PutImage: ZPixmap, 24/32-bit pixels.
        72 => {
            let format = minor;
            let (drawable, gc_id) = (r.u32(), r.u32());
            let (w, h) = (r.u16() as u32, r.u16() as u32);
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let (_left_pad, depth) = (r.u8(), r.u8());
            r.skip(2);
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let bits = depth == 1 || format == 0;
            if !bits && (format != 2 || !matches!(depth, 8 | 24 | 32)) {
                log::debug!("PutImage format {format} depth {depth}: not drawn");
                return None;
            }
            let size = w as usize * h as usize * 4;
            let mut bgra = if bits {
                // One bit a pixel (a bitmap, a shape's mask): XYBitmap
                // draws a 1 in the GC's foreground and a 0 in its
                // background; at depth 1 the bit is the pixel itself.
                let (one, zero) = if format == 0 {
                    (gc.foreground, gc.background)
                } else {
                    (1, 0)
                };
                let (one, zero) = {
                    let state = ctx.shared.state();
                    let to = |pixel: u32| match state.pixmaps.get(&drawable) {
                        Some(p) if p.depth == 1 => 0xff00_0000 | (pixel & 1),
                        Some(p) => x_color(pixel, p.depth),
                        None => x_color(
                            pixel,
                            state.windows.get(&drawable).map_or(24, |w| w.depth()),
                        ),
                    };
                    (to(one), to(zero))
                };
                let left = _left_pad as usize;
                let stride = (w as usize + left).div_ceil(32) * 4;
                let data = r.bytes(stride * h as usize);
                expand_bits(data, w as usize, h as usize, left, stride, one, zero)
            } else if depth == 8 {
                let stride = pad4(w as usize);
                let mut out = Vec::with_capacity(size);
                for row in r.bytes(stride * h as usize).chunks(stride) {
                    out.extend(row.iter().take(w as usize).flat_map(|&a| [0, 0, 0, a]));
                }
                out
            } else {
                r.bytes(size).to_vec()
            };
            bgra.resize(size, 0);
            for px in bgra.as_chunks_mut::<4>().0 {
                if bits || depth == 8 {
                    break;
                }
                if depth == 32 {
                    // Premultiplied in X; GPUI takes it straight.
                    let a = px[3] as u32;
                    for c in &mut px[..3] {
                        if let Some(v) = (*c as u32 * 255).checked_div(a) {
                            *c = v.min(255) as u8;
                        }
                    }
                } else {
                    px[3] = 255;
                }
            }
            // Into the drawable's picture: all of the image, or what its
            // clip rectangles let through (else each clipped image stayed,
            // and a browser drawing so piled up gigabytes).
            let image = (x, y, w, h);
            let pieces: Vec<(i32, i32, u32, u32)> = match &gc.clip {
                None => vec![image],
                Some(rects) => {
                    let (ox, oy) = (gc.clip_origin.0 as i32, gc.clip_origin.1 as i32);
                    rects
                        .iter()
                        .filter_map(|&(cx, cy, cw, ch)| {
                            let (x0, y0) = ((cx as i32 + ox).max(x), (cy as i32 + oy).max(y));
                            let x1 = (cx as i32 + ox + cw as i32).min(x + w as i32);
                            let y1 = (cy as i32 + oy + ch as i32).min(y + h as i32);
                            (x1 > x0 && y1 > y0)
                                .then(|| (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
                        })
                        .collect()
                }
            };
            if gc.clip.is_some() && pieces.is_empty() {
                return None;
            }
            if gc.function == 3 && ctx.put_into_canvas(drawable, image, &pieces, &bgra) {
                return None;
            }
            let bitmap = Arc::new(Bitmap {
                id: shared.bitmaps.fetch_add(1, Ordering::Relaxed),
                width: w,
                height: h,
                bgra,
            });
            ctx.draw_gc(drawable, &gc, vec![Op::Image { x, y, bitmap }]);
            None
        }
        // GetImage: the screen, native windows, and X clients' windows as
        // the host shows them.
        73 => {
            let format = minor;
            let drawable = r.u32();
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let (w, h) = (r.u16() as u32, r.u16() as u32);
            if format != 2 {
                // XYPixmap: not offered.
                return ctx.error(BAD_MATCH, drawable, major, minor);
            }
            let rect = Rect { x, y, w, h };
            let mut depth = 24;
            let pixmap = shared.state().pixmaps.get_mut(&drawable).map(|p| {
                depth = p.depth;
                (p.flat(), p.depth)
            });
            let pixels = if let Some((flat, depth)) = pixmap {
                Some(render::image_bytes(&flat, depth, (x, y, w, h)))
            } else {
                match ctx.target(drawable) {
                    None => return ctx.error(BAD_DRAWABLE, drawable, major, minor),
                    Some(Target::Root) => native.capture(
                        None,
                        Rect {
                            x: x + screen.x,
                            y: y + screen.y,
                            ..rect
                        },
                    ),
                    Some(Target::Native(win)) => {
                        let pixels = native.capture(Some(win.id), rect);
                        // Its outline is not for the core protocol.
                        if native.outlines() {
                            pixels.map(render::opaque)
                        } else {
                            pixels
                        }
                    }
                    Some(Target::Client(id)) => {
                        let found = {
                            let state = shared.state();
                            if state.windows[&id].argb {
                                depth = 32;
                            }
                            state.toplevel(id).and_then(|top| {
                                let (ox, oy) = state.offset(id);
                                state.handles.get(&top).map(|&h| (h, ox, oy))
                            })
                        };
                        found.and_then(|(handle, ox, oy)| {
                            native.capture_own(
                                handle,
                                Rect {
                                    x: x + ox,
                                    y: y + oy,
                                    ..rect
                                },
                            )
                        })
                    }
                }
            }
            .unwrap_or_else(|| vec![0; w as usize * h as usize * 4]);
            let mut b = Out::default();
            b.u32(match depth {
                32 => VISUAL32,
                24 => VISUAL,
                _ => 0,
            })
            .zeros(20)
            .bytes(&pixels);
            Some(reply(seq, depth, b.0))
        }
        // PolyText8 / PolyText16: items of (length, delta, text); length
        // 255 changes the font. 16-bit text is Unicode (big-endian).
        74 | 75 => {
            let wide = major == 75;
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(mut gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let (mut x, y) = (r.i16() as i32, r.i16() as i32);
            let mut ops = Vec::new();
            while r.left() >= 2 {
                let len = r.u8();
                if len == 0 {
                    break;
                }
                if len == 255 {
                    gc.font = Some(u32::from_be_bytes([r.u8(), r.u8(), r.u8(), r.u8()]));
                    continue;
                }
                x += r.u8() as i8 as i32;
                let text = if wide {
                    text16(r.bytes(len as usize * 2))
                } else {
                    r.bytes(len as usize).iter().map(|&c| c as char).collect()
                };
                let font = ctx.font_of(&gc);
                let width = ctx.text_width(font, &text);
                ops.push(Op::Text {
                    x,
                    y,
                    text,
                    font,
                    color: gc.foreground,
                    background: None,
                });
                x += width;
            }
            ctx.draw_gc(drawable, &gc, ops);
            None
        }
        // ImageText8 / ImageText16: text over a box of the GC's background.
        76 | 77 => {
            let len = minor as usize;
            let (drawable, gc_id) = (r.u32(), r.u32());
            let Some(gc) = ctx.gc(gc_id) else {
                return ctx.error(BAD_GC, gc_id, major, minor);
            };
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let text = if major == 77 {
                text16(r.bytes(len * 2))
            } else {
                r.bytes(len).iter().map(|&c| c as char).collect()
            };
            let font = ctx.font_of(&gc);
            let m = ctx.metrics(font);
            let width = ctx.text_width(font, &text).max(0) as u32;
            let height = (m.ascent + m.descent).max(0) as u32;
            let top = y - m.ascent as i32;
            ctx.draw_gc(
                drawable,
                &gc,
                vec![Op::Text {
                    x,
                    y,
                    text,
                    font,
                    color: gc.foreground,
                    background: Some((gc.background, x, top, width, height)),
                }],
            );
            None
        }
        // AllocColor: true colour, the pixel is the colour.
        84 => {
            let _colormap = r.u32();
            let (red, green, blue) = (r.u16(), r.u16(), r.u16());
            let pixel = ((red as u32 >> 8) << 16) | ((green as u32 >> 8) << 8) | (blue as u32 >> 8);
            let mut b = Out::default();
            b.u16(red & 0xff00)
                .u16(green & 0xff00)
                .u16(blue & 0xff00)
                .zeros(2)
                .u32(pixel);
            Some(reply(seq, 0, b.0))
        }
        // AllocNamedColor
        85 => {
            let _colormap = r.u32();
            let len = r.u16() as usize;
            r.skip(2);
            let name = String::from_utf8_lossy(r.bytes(len)).into_owned();
            let Some(rgb) = draw::parse_color(&name) else {
                return ctx.error(BAD_NAME, 0, major, minor);
            };
            let mut b = Out::default();
            b.u32(rgb);
            for _ in 0..2 {
                b.u16(((rgb >> 16) & 0xff) as u16 * 257)
                    .u16(((rgb >> 8) & 0xff) as u16 * 257)
                    .u16((rgb & 0xff) as u16 * 257);
            }
            Some(reply(seq, 0, b.0))
        }
        // QueryColors: true colour, the pixel is the colour.
        91 => {
            let _colormap = r.u32();
            let mut pixels = Vec::new();
            while r.left() >= 4 {
                pixels.push(r.u32());
            }
            let mut b = Out::default();
            b.u16(pixels.len() as u16).zeros(22);
            for p in pixels {
                b.u16(((p >> 16) & 0xff) as u16 * 257)
                    .u16(((p >> 8) & 0xff) as u16 * 257)
                    .u16((p & 0xff) as u16 * 257)
                    .zeros(2);
            }
            Some(reply(seq, 0, b.0))
        }
        // LookupColor
        92 => {
            let _colormap = r.u32();
            let len = r.u16() as usize;
            r.skip(2);
            let name = String::from_utf8_lossy(r.bytes(len)).into_owned();
            let Some(rgb) = draw::parse_color(&name) else {
                return ctx.error(BAD_NAME, 0, major, minor);
            };
            let mut b = Out::default();
            for _ in 0..2 {
                b.u16(((rgb >> 16) & 0xff) as u16 * 257)
                    .u16(((rgb >> 8) & 0xff) as u16 * 257)
                    .u16((rgb & 0xff) as u16 * 257);
            }
            Some(reply(seq, 0, b.0))
        }
        // CreateCursor (from pixmaps): an arrow.
        93 => {
            let id = r.u32();
            shared.state().cursors.insert(id, CursorShape::Arrow);
            None
        }
        // CreateGlyphCursor: from the cursor font, its shape.
        94 => {
            let (id, font, _mask_font) = (r.u32(), r.u32(), r.u32());
            let glyph = r.u16();
            let mut state = shared.state();
            let shape = match state.fonts.get(&font) {
                Some((_, _, true)) => {
                    state.glyph_cursors.insert(id, (font, glyph));
                    CursorShape::of_glyph(glyph)
                }
                _ => CursorShape::Arrow,
            };
            state.cursors.insert(id, shape);
            None
        }
        // FreeCursor
        95 => {
            let id = r.u32();
            let mut state = shared.state();
            state.cursors.remove(&id);
            state.glyph_cursors.remove(&id);
            None
        }
        // QueryExtension
        98 => {
            let len = r.u16() as usize;
            r.skip(2);
            let name = r.bytes(len);
            let found = extensions().find(|e| e.0 == name);
            let (major, event, error) = found.map_or((0, 0, 0), |e| (e.1, e.2, e.3));
            let mut b = Out::default();
            b.u8(found.is_some() as u8).u8(major).u8(event).u8(error);
            Some(reply(seq, 0, b.0))
        }
        // ListExtensions
        99 => {
            let mut b = Out::default();
            b.zeros(24);
            for (name, ..) in extensions() {
                b.u8(name.len() as u8).bytes(name);
            }
            Some(reply(seq, extensions().count() as u8, b.0))
        }
        XKB => xkb::request(ctx, minor, body),
        XINPUT => xinput::request(ctx, minor, body),
        SYNC => sync::request(ctx, minor, body),
        PRESENT => present::request(ctx, minor, body),
        RANDR => randr::request(ctx, minor, body),
        SHAPE => shape::request(ctx, minor, body),
        RENDER => render::request(ctx, minor, body),
        GLX => glx::request(ctx, minor, body),
        // XGE QueryVersion: 1.0.
        XGE => {
            let mut b = Out::default();
            b.u16(1).u16(0);
            Some(reply(seq, 0, b.0))
        }
        // BigReqEnable
        BIG_REQUESTS => {
            ctx.big_requests = true;
            let mut b = Out::default();
            b.u32(BIG_REQUEST_UNITS);
            Some(reply(seq, 0, b.0))
        }
        // GetKeyboardMapping: four keysyms per keycode (US plain, shifted;
        // Russian plain, shifted).
        101 => {
            let first = r.u8();
            let count = r.u8();
            let mut b = Out::default();
            b.zeros(24);
            for keycode in first..first.saturating_add(count) {
                for sym in keymap::keysyms(keycode) {
                    b.u32(sym);
                }
            }
            Some(reply(seq, 4, b.0))
        }
        // GetFontPath: empty.
        52 => Some(reply(seq, 0, vec![0; 24])),
        // QueryBestSize: what was asked.
        97 => {
            let _drawable = r.u32();
            let (w, h) = (r.u16(), r.u16());
            let mut b = Out::default();
            b.u16(w).u16(h);
            Some(reply(seq, 0, b.0))
        }
        // GetKeyboardControl: defaults (no LEDs, auto-repeat on).
        103 => {
            let mut b = Out::default();
            b.u32(0) // LED mask
                .u8(0) // key click percent
                .u8(50) // bell percent
                .u16(400) // bell pitch
                .u16(100) // bell duration
                .zeros(2)
                .bytes(&[0xff; 32]); // auto-repeats
            Some(reply(seq, 1, b.0))
        }
        // GetPointerControl: acceleration 2/1 past 4 pixels.
        106 => {
            let mut b = Out::default();
            b.u16(2).u16(1).u16(4);
            Some(reply(seq, 0, b.0))
        }
        // GetScreenSaver: off.
        108 => Some(reply(seq, 0, vec![0; 24])),
        // ListHosts: access control off, no hosts.
        110 => Some(reply(seq, 0, vec![0; 24])),
        // GetPointerMapping: three buttons.
        117 => {
            let mut b = vec![0u8; 24];
            b.extend([1, 2, 3]);
            Some(reply(seq, 3, b))
        }
        // GetModifierMapping: two keycodes per modifier.
        // KillClient: the client owning the resource is cut off (0, all
        // temporary clients: there are none).
        113 => {
            let id = r.u32();
            if id == 0 {
                return None;
            }
            let owner = {
                let state = shared.state();
                state
                    .windows
                    .get(&id)
                    .map(|w| w.owner)
                    .or_else(|| state.pixmaps.get(&id).map(|p| p.owner))
                    .or_else(|| state.gcs.get(&id).map(|g| g.owner))
            };
            let base = (id >> 21) & 0xff;
            let client = owner.or_else(|| {
                lock(&shared.conns)
                    .keys()
                    .copied()
                    .find(|c| c & 0xff == base)
            });
            match client {
                Some(client) => shared.cut_off(client),
                None => return ctx.error(BAD_VALUE, id, major, minor),
            }
            None
        }
        119 => {
            let mut b = vec![0u8; 24];
            b.extend(keymap::modifier_keycodes());
            Some(reply(seq, 2, b))
        }
        _ => {
            if WITH_REPLY.contains(&major) {
                log::debug!("X request {major} answered with BadImplementation");
                ctx.error(BAD_IMPLEMENTATION, 0, major, 0)
            } else {
                log::trace!("X request {major} ignored");
                None
            }
        }
    }
}

fn stroke(gc: &Gc, points: Vec<(f32, f32)>) -> Op {
    Op::Stroke {
        points,
        pen: gc.pen(),
    }
}

/// The images of a _NET_WM_ICON: width, height, then ARGB pixels; again.
fn icons(data: &[u8]) -> Vec<(u32, u32, Vec<u32>)> {
    let values: Vec<u32> = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    let mut out = Vec::new();
    let mut rest = &values[..];
    while let [w, h, tail @ ..] = rest {
        let n = (*w as usize).saturating_mul(*h as usize);
        if n == 0 || n > tail.len() || *w > 1024 || *h > 1024 {
            break;
        }
        out.push((*w, *h, tail[..n].to_vec()));
        rest = &tail[n..];
    }
    out
}

/// The window that owns `_XSETTINGS_S0`: not on the screen (no parent).
fn manager_window() -> ClientWindow {
    ClientWindow {
        owner: 0,
        parent: 0,
        x: 0,
        y: 0,
        w: 1,
        h: 1,
        border: 0,
        mapped: false,
        override_redirect: true,
        lowered: false,
        background: None,
        argb: false,
        cursor: None,
        masks: HashMap::new(),
        xi_masks: HashMap::new(),
        order: 0,
        ops: Vec::new(),
    }
}

/// 16-bit text (CHAR2B, big-endian) as Unicode.
fn text16(bytes: &[u8]) -> String {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| char::from_u32(u16::from_be_bytes(*c) as u32).unwrap_or('?'))
        .collect()
}

fn property_notify(
    state: &State,
    window: u32,
    property: u32,
    deleted: u8,
    time: u32,
    out: &mut Outbox,
) {
    let mut e = Out::default();
    e.u8(PROPERTY_NOTIFY)
        .u8(0)
        .u16(0)
        .u32(window)
        .u32(property)
        .u32(time)
        .u8(deleted)
        .zeros(15);
    let event: [u8; 32] = e.0.try_into().expect("32 bytes");
    let masks = if window == ROOT {
        Some(&state.root_masks)
    } else {
        state.windows.get(&window).map(|w| &w.masks)
    };
    for (&client, &m) in masks.into_iter().flatten() {
        if m & PROPERTY_CHANGE_MASK != 0 {
            out.push((client, event.into()));
        }
    }
}

fn selection_request(
    time: u32,
    owner: u32,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
) -> [u8; 32] {
    let mut e = Out::default();
    e.u8(SELECTION_REQUEST)
        .u8(0)
        .u16(0)
        .u32(time)
        .u32(owner)
        .u32(requestor)
        .u32(selection)
        .u32(target)
        .u32(property)
        .zeros(4);
    e.0.try_into().expect("32 bytes")
}

/// Points of PolyPoint, PolyLine, FillPoly (relative: each from the
/// previous one).
fn read_points(r: &mut In, relative: bool) -> Vec<(f32, f32)> {
    let mut points: Vec<(f32, f32)> = Vec::new();
    while r.left() >= 4 {
        let (mut x, mut y) = (r.i16() as f32, r.i16() as f32);
        if relative && let Some(&(px, py)) = points.last() {
            x += px;
            y += py;
        }
        points.push((x, y));
    }
    points
}

/// QueryFont's reply: bounds, Latin-1 characters 0..=255.
fn query_font(seq: u16, m: &FontMetrics) -> Vec<u8> {
    let max_advance = m.advances.iter().copied().max().unwrap_or(0);
    let min_advance = m.advances.iter().copied().min().unwrap_or(0);
    let char_info = |b: &mut Out, advance: i16| {
        b.i16(0)
            .i16(advance)
            .i16(advance)
            .i16(m.ascent)
            .i16(m.descent)
            .u16(0);
    };
    let mut b = Out::default();
    char_info(&mut b, min_advance);
    b.zeros(4);
    char_info(&mut b, max_advance);
    b.zeros(4);
    b.u16(0) // min char
        .u16(255) // max char
        .u16(b'?' as u16) // default char
        .u16(0) // properties
        .u8(0) // left to right
        .u8(0)
        .u8(0)
        .u8(1) // all chars exist
        .i16(m.ascent)
        .i16(m.descent)
        .u32(256);
    for &advance in &m.advances {
        char_info(&mut b, advance);
    }
    reply(seq, 0, b.0)
}

fn target(shared: &Shared, id: u32) -> Option<Target> {
    if id == ROOT {
        return Some(Target::Root);
    }
    let native = shared.state().x_to_native.get(&id).copied();
    if let Some(native) = native {
        return shared.native.window(native).map(Target::Native);
    }
    shared
        .state()
        .windows
        .contains_key(&id)
        .then_some(Target::Client(id))
}

/// ICCCM's request to minimize a window, sent to the root (XIconifyWindow):
/// done here, unless a window manager runs on this display.
fn iconify(shared: &Shared, event: &[u8; 32]) {
    const CLIENT_MESSAGE: u8 = 33;
    const ICONIC_STATE: u32 = 3;
    const SUBSTRUCTURE_REDIRECT: u32 = 1 << 20;
    let word = |at: usize| u32::from_le_bytes(event[at..at + 4].try_into().expect("4 bytes"));
    let (id, message, wanted) = (word(4), word(8), word(12));
    if event[0] & 0x7f != CLIENT_MESSAGE || wanted != ICONIC_STATE {
        return;
    }
    {
        let state = shared.state();
        if state.atoms.name(message) != Some("WM_CHANGE_STATE")
            || state
                .root_masks
                .values()
                .any(|m| m & SUBSTRUCTURE_REDIRECT != 0)
        {
            return;
        }
    }
    let handle = match target(shared, id) {
        Some(Target::Native(w)) => Some(w.id),
        Some(Target::Client(id)) => {
            let state = shared.state();
            let popup = state.windows.get(&id).is_none_or(|w| w.override_redirect);
            state.handles.get(&id).copied().filter(|_| !popup)
        }
        _ => None,
    };
    if let Some(handle) = handle {
        shared.native.act(handle, Action::Minimize);
    }
}

/// Where a window's origin is, relative to the root.
fn origin(shared: &Shared, id: u32) -> Option<(i32, i32)> {
    let screen = shared.native.screen();
    match target(shared, id)? {
        Target::Root => Some((0, 0)),
        Target::Native(w) => Some((w.rect.x - screen.x, w.rect.y - screen.y)),
        Target::Client(id) => {
            let state = shared.state();
            let top = state.toplevel(id)?;
            let (tx, ty) = state.positions.get(&top).copied().unwrap_or_else(|| {
                let w = &state.windows[&top];
                (w.x as i32, w.y as i32)
            });
            let (ox, oy) = state.offset(id);
            Some((tx + ox, ty + oy))
        }
    }
}

/// The root's topmost child under a screen point, as an X id (0: none).
/// Clients' popups are over everything; then the platform's stacking,
/// where a window of ours that shows a client's is that client's; then
/// clients' windows the platform does not list. Windows are passed through
/// where SHAPE says they do not take the pointer.
fn window_at(shared: &Shared, x: i32, y: i32) -> u32 {
    let screen = shared.native.screen();
    let natives = shared.native.windows();
    let mut state = shared.state();
    let client = |state: &State| {
        state.children(ROOT).into_iter().rev().find(|&id| {
            let w = &state.windows[&id];
            // Dockapps are shown in the dock, not where they say.
            w.mapped
                && !w.override_redirect
                && !dockapp::is_dockapp_window(state, id)
                && state.root_origin(id).is_some_and(|(ox, oy)| {
                    let (x, y) = (x - screen.x - ox, y - screen.y - oy);
                    shape::input(state, id).is_some_and(|r| shape::contains(&r, x, y))
                })
        })
    };
    if let Some((popup, _, _)) = state.popup_at((x - screen.x, y - screen.y)) {
        return popup;
    }
    let under = natives
        .iter()
        .rev()
        .filter(|w| !w.minimized && w.rect.contains(x, y));
    for w in under {
        let Some(id) = state.listed_id(w) else {
            continue;
        };
        // A client's shape has holes.
        let shaped = [shape::BOUNDING, shape::INPUT]
            .iter()
            .any(|&kind| state.regions.contains_key(&(id, kind)));
        let inside = || {
            let (ox, oy) = state.root_origin(id)?;
            let (x, y) = (x - screen.x - ox, y - screen.y - oy);
            Some(shape::input(&state, id).is_some_and(|r| shape::contains(&r, x, y)))
        };
        if !shaped || inside().unwrap_or(true) {
            return id;
        }
    }
    client(&state).unwrap_or(0)
}

/// The native window `window` is, if `property` is its
/// `_NET_WM_ICON_GEOMETRY`.
fn icon_geometry_of(shared: &Shared, window: u32, property: u32) -> Option<u64> {
    let state = shared.state();
    (state.atoms.name(property) == Some("_NET_WM_ICON_GEOMETRY"))
        .then(|| state.x_to_native.get(&window).copied())
        .flatten()
}

/// Removes a property clients set, with its PropertyNotify.
fn delete_property(ctx: &mut Ctx, window: u32, property: u32) {
    let shared = ctx.shared;
    let there = icon_geometry_of(shared, window, property).is_some_and(|id| {
        shared.native.icon_geometry(id).is_some() && shared.native.set_icon_geometry(id, None)
    });
    let mut state = shared.state();
    if state.properties.remove(&(window, property)).is_some() || there {
        property_notify(&state, window, property, 1, shared.time(), &mut ctx.out);
    }
}

/// The atoms of properties a window has without anyone setting them.
fn generated_atoms(shared: &Shared, target: &Target) -> Vec<u32> {
    // Those a native window may have or not: asked before the state is
    // locked.
    let told = match target {
        Target::Native(w) => [
            shared.native.icon(w.id).map(|_| "_NET_WM_ICON"),
            shared
                .native
                .icon_geometry(w.id)
                .map(|_| "_NET_WM_ICON_GEOMETRY"),
            shared.native.desktops().map(|_| "_NET_WM_DESKTOP"),
        ]
        .into_iter()
        .flatten()
        .collect(),
        Target::Root => {
            let mut names = desktops::root_atoms(shared);
            names.extend(gestures::root_atom(shared));
            names
        }
        _ => Vec::new(),
    };
    let mut state = shared.state();
    let names: &[&str] = match target {
        Target::Root => &[
            "_NET_SUPPORTED",
            "_NET_CLIENT_LIST",
            "_NET_CLIENT_LIST_STACKING",
            "_NET_ACTIVE_WINDOW",
            "RESOURCE_MANAGER",
        ],
        Target::Native(_) => &[
            "WM_NAME",
            "_NET_WM_NAME",
            "WM_CLASS",
            "WM_HINTS",
            "_NET_WM_PID",
            "_NET_WM_STATE",
        ],
        Target::Client(id) if dockapp::is_dockapp_window(&state, *id) => {
            &["_NET_WM_WINDOW_TYPE", "_NET_WM_STATE", "_NET_WM_DESKTOP"]
        }
        Target::Client(_) => &[],
    };
    let names = names.iter().copied().chain(told);
    names.map(|n| state.atoms.intern(n)).collect()
}

/// The value of a property: made from the native window (or the list of
/// them, on the root), else what a client stored.
fn property_of(shared: &Shared, target: &Target, window: u32, property: u32) -> Option<Property> {
    let name = shared.state().atoms.name(property)?.to_string();
    let atoms = |list: &[u32]| {
        list.iter()
            .flat_map(|a| a.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let generated = match (target, name.as_str()) {
        (Target::Root, "_NET_CLIENT_LIST" | "_NET_CLIENT_LIST_STACKING") => {
            let windows = shared.native.windows();
            let mut state = shared.state();
            let ids: Vec<u32> = windows.iter().filter_map(|w| state.listed_id(w)).collect();
            Some((ATOM_WINDOW, 32, atoms(&ids)))
        }
        (Target::Root, "_NET_ACTIVE_WINDOW") => {
            let focused = shared
                .native
                .focused()
                .and_then(|id| shared.native.window(id))
                .and_then(|w| shared.state().listed_id(&w));
            let id = focused.unwrap_or(0);
            Some((ATOM_WINDOW, 32, atoms(&[id])))
        }
        (Target::Root, "_NET_SUPPORTED") => {
            let desktops = desktops::root_atoms(shared);
            let messages = desktops::root_messages(shared);
            let mut state = shared.state();
            let list: Vec<u32> = [
                "_NET_SUPPORTED",
                "_NET_CLIENT_LIST",
                "_NET_CLIENT_LIST_STACKING",
                "_NET_ACTIVE_WINDOW",
                "_NET_WM_NAME",
                "_NET_WM_PID",
                "_NET_WM_STATE",
                "_NET_WM_STATE_HIDDEN",
                "_NET_WM_STATE_STICKY",
                "_NET_WM_STATE_BELOW",
                "_NET_WM_STATE_SKIP_TASKBAR",
                "_NET_WM_STATE_SKIP_PAGER",
                "_NET_WM_WINDOW_TYPE",
                "_NET_WM_WINDOW_TYPE_DESKTOP",
                "_NET_WM_DESKTOP",
            ]
            .iter()
            .chain(&desktops)
            .chain(&messages)
            .map(|n| state.atoms.intern(n))
            .collect();
            Some((ATOM_ATOM, 32, atoms(&list)))
        }
        (Target::Native(w), "_NET_WM_DESKTOP") => desktops::window_property(shared, w.id),
        // Unless a client (xrdb) stored its own.
        (Target::Root, "RESOURCE_MANAGER")
            if !shared.state().properties.contains_key(&(window, property)) =>
        {
            let look = shared.state().look.clone().unwrap_or_default();
            // Cursors stay the cursor font's: there is no RENDER for
            // themes' image cursors.
            let mut text = b"Xcursor.theme:\tcore\n".to_vec();
            text.extend(xsettings::resources(&Look {
                cursor_theme: None,
                ..look
            }));
            Some((ATOM_STRING, 8, text))
        }
        (Target::Native(w), "WM_NAME") => {
            // STRING is Latin-1: what does not fit becomes '?'.
            let latin1 = w
                .title
                .chars()
                .map(|c| if (c as u32) < 256 { c as u8 } else { b'?' });
            Some((ATOM_STRING, 8, latin1.collect()))
        }
        (Target::Native(w), "_NET_WM_NAME") => {
            let utf8 = shared.state().atoms.intern("UTF8_STRING");
            Some((utf8, 8, w.title.as_bytes().to_vec()))
        }
        (Target::Native(w), "WM_CLASS") => {
            let mut class = w.app.clone().into_bytes();
            class.push(0);
            let mut capitalized = w.app.chars();
            if let Some(first) = capitalized.next() {
                class.extend(first.to_uppercase().to_string().bytes());
                class.extend(capitalized.as_str().bytes());
            }
            class.push(0);
            Some((ATOM_STRING, 8, class))
        }
        (Target::Native(w), "WM_HINTS") => {
            // Only InputHint: flags, input, then the seven fields unset.
            let mut hints = [0; 9];
            hints[0] = 1;
            hints[1] = u32::from(w.takes_focus);
            Some((ATOM_WM_HINTS, 32, atoms(&hints)))
        }
        (Target::Native(w), "_NET_WM_PID") => Some((ATOM_CARDINAL, 32, atoms(&[w.pid]))),
        (Target::Native(w), "_NET_WM_ICON") => {
            let icon = shared.native.icon(w.id);
            icon.map(|icon| (ATOM_CARDINAL, 32, atoms(&icon)))
        }
        (Target::Native(w), "_NET_WM_ICON_GEOMETRY") => {
            let geometry = shared.native.icon_geometry(w.id);
            geometry.map(|g| (ATOM_CARDINAL, 32, atoms(&g)))
        }
        // A dockapp's windows are part of the desktop (a widget), whatever
        // the client says: tools that manage windows leave them alone.
        (Target::Client(id), "_NET_WM_WINDOW_TYPE" | "_NET_WM_STATE" | "_NET_WM_DESKTOP")
            if dockapp::is_dockapp_window(&shared.state(), *id) =>
        {
            let mut state = shared.state();
            Some(match name.as_str() {
                "_NET_WM_WINDOW_TYPE" => {
                    let desktop = state.atoms.intern("_NET_WM_WINDOW_TYPE_DESKTOP");
                    (ATOM_ATOM, 32, atoms(&[desktop]))
                }
                "_NET_WM_STATE" => {
                    let list: Vec<u32> = dockapp::WIDGET_STATE
                        .iter()
                        .map(|n| state.atoms.intern(n))
                        .collect();
                    (ATOM_ATOM, 32, atoms(&list))
                }
                // On every desktop.
                _ => (ATOM_CARDINAL, 32, atoms(&[u32::MAX])),
            })
        }
        // What the client set, and what a window manager would add.
        (Target::Client(id), "_NET_WM_STATE") => {
            let handle = shared.state().handles.get(id).copied();
            let minimized = handle
                .and_then(|h| shared.native.window(h))
                .is_some_and(|w| w.minimized);
            minimized.then(|| {
                let mut state = shared.state();
                let hidden = state.atoms.intern("_NET_WM_STATE_HIDDEN");
                let set = state.properties.get(&(window, property));
                let mut list = set.map_or(Vec::new(), |(_, _, data)| data.clone());
                list.extend(hidden.to_le_bytes());
                (ATOM_ATOM, 32, list)
            })
        }
        (Target::Native(w), "_NET_WM_STATE") => {
            let hidden = shared.state().atoms.intern("_NET_WM_STATE_HIDDEN");
            let list = if w.minimized {
                vec![hidden]
            } else {
                Vec::new()
            };
            Some((ATOM_ATOM, 32, atoms(&list)))
        }
        (Target::Root, name) => desktops::root_property(shared, name),
        _ => None,
    };
    generated.or_else(|| shared.state().properties.get(&(window, property)).cloned())
}

fn get_property(
    seq: u16,
    value: Option<Property>,
    kind: u32,
    offset: usize,
    length: usize,
    major: u8,
    minor: u8,
) -> Vec<u8> {
    let mut b = Out::default();
    let Some((actual, format, data)) = value else {
        b.u32(0).u32(0).u32(0).zeros(12);
        return reply(seq, 0, b.0);
    };
    if kind != 0 && kind != actual {
        // Wrong type asked: the type and size only.
        b.u32(actual).u32(data.len() as u32).u32(0).zeros(12);
        return reply(seq, format, b.0);
    }
    let start = offset * 4;
    if start > data.len() {
        return error(seq, BAD_VALUE, offset as u32, major, minor);
    }
    let take = (data.len() - start).min(length.saturating_mul(4));
    let unit = (format as usize / 8).max(1);
    b.u32(actual)
        .u32((data.len() - start - take) as u32)
        .u32((take / unit) as u32)
        .zeros(12)
        .bytes(&data[start..start + take]);
    reply(seq, format, b.0)
}

#[cfg(test)]
mod tests {
    use super::expand_bits;

    #[test]
    fn one_bit_rows_are_lsb_first_and_padded() {
        // 3x2, rows padded to 32 bits, one bit of left pad: row 0 is
        // 1 0 1, row 1 is 0 1 0.
        let data = [0b1010, 0, 0, 0, 0b0100, 0, 0, 0];
        let px = expand_bits(&data, 3, 2, 1, 4, 0xff00_0001, 0xff00_0000);
        let set: Vec<bool> = px.chunks(4).map(|p| p[0] == 1).collect();
        assert_eq!(set, [true, false, true, false, true, false]);
    }
}
