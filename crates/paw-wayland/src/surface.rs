//! How our own windows are named to the compositor.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wayland_backend::client::ObjectId;
use wayland_client::Proxy as _;
use wayland_client::protocol::wl_surface::WlSurface;

/// The number of a window's `wl_surface` in this process's connection: with
/// the process, what the compositor knows it by.
pub fn surface_id(window: &impl HasWindowHandle) -> Option<u32> {
    let handle = window.window_handle().ok()?;
    let RawWindowHandle::Wayland(raw) = handle.as_raw() else {
        return None;
    };
    // SAFETY: the handle borrows the window, whose surface this is, so it
    // is there while we look.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), raw.surface.as_ptr().cast()) };
    id.ok().map(|id| id.protocol_id())
}
