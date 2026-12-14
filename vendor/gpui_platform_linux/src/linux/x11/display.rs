use std::rc::Rc;

use anyhow::Context as _;
use uuid::Uuid;
use x11rb::{
    connection::Connection as _, protocol::xproto::ConnectionExt as _, xcb_ffi::XCBConnection,
};

use gpui::{Bounds, DisplayId, Pixels, PlatformDisplay, Size, px};

// PawShell: the screen's size is read from the server each time it is
// asked for. The connection's setup data (what this read alone) is the
// size at connection time, so a display mode changed later (xrandr, a
// settings app, a VM window resized) was never seen.
pub(crate) struct X11Display {
    xcb: Rc<XCBConnection>,
    root: u32,
    scale_factor: f32,
    x_screen_index: usize,
    bounds: Bounds<Pixels>,
    uuid: Uuid,
}

impl std::fmt::Debug for X11Display {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X11Display")
            .field("x_screen_index", &self.x_screen_index)
            .field("bounds", &self.bounds)
            .finish()
    }
}

impl X11Display {
    pub(crate) fn new(
        xcb: &Rc<XCBConnection>,
        scale_factor: f32,
        x_screen_index: usize,
    ) -> anyhow::Result<Self> {
        let screen = xcb
            .setup()
            .roots
            .get(x_screen_index)
            .with_context(|| format!("No screen found with index {x_screen_index}"))?;
        Ok(Self {
            xcb: xcb.clone(),
            root: screen.root,
            scale_factor,
            x_screen_index,
            bounds: Bounds {
                origin: Default::default(),
                size: Size {
                    width: px(screen.width_in_pixels as f32 / scale_factor),
                    height: px(screen.height_in_pixels as f32 / scale_factor),
                },
            },
            uuid: Uuid::from_bytes([0; 16]),
        })
    }
}

impl PlatformDisplay for X11Display {
    // An X screen spans every monitor, so it has no single refresh rate.
    fn refresh_interval(&self) -> Option<std::time::Duration> {
        None
    }

    fn id(&self) -> DisplayId {
        DisplayId::new(self.x_screen_index as u64)
    }

    fn uuid(&self) -> anyhow::Result<Uuid> {
        Ok(self.uuid)
    }

    fn bounds(&self) -> Bounds<Pixels> {
        // The root window's geometry is the screen's current size.
        let Some(geometry) = self
            .xcb
            .get_geometry(self.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
        else {
            return self.bounds;
        };
        Bounds {
            origin: Default::default(),
            size: Size {
                width: px(geometry.width as f32 / self.scale_factor),
                height: px(geometry.height as f32 / self.scale_factor),
            },
        }
    }
}
