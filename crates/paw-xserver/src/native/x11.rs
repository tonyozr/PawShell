//! Another X display as the platform (experimental): PawShell's server in
//! front of the X server the shell runs on (`x11.server` `on` or `widgets`
//! with a display there already). X clients get our server and see an empty root
//! of the display's size; their windows are GPUI's, drawn on that display.
//! The display's own windows are not shown to them, nor its clipboard.

use std::sync::Arc;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConfigureWindowAux, ConnectionExt as _, PropMode, Window};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::{Action, Native, NativeWindow, Rect};

pub(super) struct X11Display {
    conn: RustConnection,
    root: Window,
    net_wm_icon: u32,
}

impl X11Display {
    /// The display `name` names (`$DISPLAY` when None).
    pub(super) fn connect(name: Option<&str>) -> anyhow::Result<Arc<dyn Native>> {
        let (conn, screen) = x11rb::connect(name)?;
        let root = conn.setup().roots[screen].root;
        let net_wm_icon = conn.intern_atom(false, b"_NET_WM_ICON")?.reply()?.atom;
        Ok(Arc::new(Self {
            conn,
            root,
            net_wm_icon,
        }))
    }
}

impl Native for X11Display {
    fn screen(&self) -> Rect {
        let (w, h) = self
            .conn
            .get_geometry(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((1920, 1080), |g| (g.width as u32, g.height as u32));
        Rect { x: 0, y: 0, w, h }
    }
    fn windows(&self) -> Vec<NativeWindow> {
        Vec::new()
    }
    fn focused(&self) -> Option<u64> {
        None
    }
    fn pointer(&self) -> (i32, i32) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, 0), |p| (p.root_x as i32, p.root_y as i32))
    }
    fn capture(&self, _window: Option<u64>, rect: Rect) -> Option<Vec<u8>> {
        Some(vec![0; rect.w as usize * rect.h as usize * 4])
    }
    fn act(&self, _id: u64, _action: Action) {}

    fn place_own(&self, handle: u64, x: i32, y: i32) {
        let _ = self
            .conn
            .configure_window(handle as Window, &ConfigureWindowAux::new().x(x).y(y));
        let _ = self.conn.flush();
    }

    fn own_popup(&self, handle: u64, rect: Rect) {
        // GPUI made it override-redirect (a pop-up): placed by us.
        let window = handle as Window;
        let _ = self.conn.configure_window(
            window,
            &ConfigureWindowAux::new()
                .x(rect.x)
                .y(rect.y)
                .width(rect.w.max(1))
                .height(rect.h.max(1)),
        );
        let _ = self.conn.flush();
    }

    fn set_own_icon(&self, handle: u64, icons: &[(u32, u32, Vec<u32>)]) {
        let mut data = Vec::new();
        for (w, h, pixels) in icons {
            data.extend([*w, *h]);
            data.extend(pixels);
        }
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            handle as Window,
            self.net_wm_icon,
            AtomEnum::CARDINAL,
            &data,
        );
        let _ = self.conn.flush();
    }
}
