//! Pictures of displays and windows for apps: screenshots, recordings, and
//! sharing the screen (the portal, `xdg-desktop-portal-wlr`, takes them
//! here). Two protocols: `ext-image-copy-capture`, for displays and
//! windows, and the older `wlr-screencopy`, for displays, which many tools
//! still use. The shell is told who takes them ([`ipc::Event::Activity`]).
//!
//! A picture is taken at once the first time, and then when something was
//! drawn since the one before.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use paw_core::activity::{Deed, Report, Way, Whom};
use paw_wayland::ipc::{self, Rect};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Fourcc};
use smithay::backend::renderer::Bind;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1::{
        self as window_sources, ExtForeignToplevelImageCaptureSourceManagerV1 as WindowSources,
    },
    ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
    ext_output_image_capture_source_manager_v1::{
        self as output_sources, ExtOutputImageCaptureSourceManagerV1 as OutputSources,
    },
};
use smithay::reexports::wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1::{
        self as cursor_session, ExtImageCopyCaptureCursorSessionV1 as CursorSession,
    },
    ext_image_copy_capture_frame_v1::{self as ext_frame, ExtImageCopyCaptureFrameV1 as ExtFrame},
    ext_image_copy_capture_manager_v1::{
        self as ext_manager, ExtImageCopyCaptureManagerV1 as ExtManager,
    },
    ext_image_copy_capture_session_v1::{
        self as ext_session, ExtImageCopyCaptureSessionV1 as ExtSession,
    },
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self as wlr_frame, ZwlrScreencopyFrameV1 as WlrFrame},
    zwlr_screencopy_manager_v1::{self as wlr_manager, ZwlrScreencopyManagerV1 as WlrManager},
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::{wl_output, wl_shm};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::Transform;
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::foreign_toplevel_list::ForeignToplevelHandle;
use smithay::wayland::shm::{with_buffer_contents, with_buffer_contents_mut};

use crate::render::{Element, GROUND, View, shoot};
use crate::state::{ClientState, Paw};

/// How often the shell is told of one that goes on.
const TELL: Duration = Duration::from_secs(1);

/// What a picture is of.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// An area of an output (from its corner, logical); none: all of it.
    Output(Output, Option<Rect>),
    Window(u64),
    /// It is gone, or never was.
    Nothing,
}

/// One who takes pictures one after another.
pub struct Session {
    source: Source,
    cursor: bool,
    /// [`Paw::drawn`] at the last picture; none before the first.
    seen: Mutex<Option<u64>>,
    /// The size told.
    size: Mutex<(i32, i32)>,
}

#[derive(Default)]
pub struct FrameState {
    buffer: Option<WlBuffer>,
    used: bool,
}

pub struct ExtFrameData {
    session: ExtSession,
    state: Mutex<FrameState>,
}

pub struct WlrFrameData {
    source: Source,
    cursor: bool,
    used: Mutex<bool>,
}

#[derive(Clone)]
enum Frame {
    Ext(ExtFrame),
    Wlr(WlrFrame),
}

/// A picture asked for.
struct Wanted {
    frame: Frame,
    buffer: WlBuffer,
    source: Source,
    cursor: bool,
    /// Not before something is drawn after this.
    after: Option<u64>,
    pid: i32,
}

#[derive(Default)]
pub struct Captures {
    wanted: Vec<Wanted>,
    /// How many times something was drawn.
    drawn: u64,
    /// Who takes pictures of what, and when the shell was last told.
    told: Vec<(i32, Option<u64>, Instant)>,
}

pub fn announce(dh: &DisplayHandle) {
    dh.create_global::<Paw, OutputSources, _>(1, ());
    dh.create_global::<Paw, WindowSources, _>(1, ());
    dh.create_global::<Paw, ExtManager, _>(1, ());
    dh.create_global::<Paw, WlrManager, _>(3, ());
}

fn source_of_output(output: &wl_output::WlOutput, area: Option<Rect>) -> Source {
    Output::from_resource(output).map_or(Source::Nothing, |o| Source::Output(o, area))
}

fn pid_of(client: &Client) -> i32 {
    client.get_data::<ClientState>().map_or(0, |c| c.pid)
}

impl Paw {
    /// Something was drawn: those waiting for a change get it.
    pub fn drawn(&mut self) {
        self.captures.drawn += 1;
    }

    /// What a source shows: the area of the screen (of a window, its
    /// frame), the scale, and the size in pixels.
    fn extent(&self, source: &Source) -> Option<(Rect, f64, (i32, i32))> {
        match source {
            Source::Output(output, area) => {
                if !self.outputs.contains(output) {
                    return None;
                }
                let scale = output.current_scale().fractional_scale();
                let whole = Paw::output_rect(output);
                let Some(area) = area else {
                    let size = output.current_mode()?.size;
                    let size = output.current_transform().transform_size(size);
                    return Some((whole, scale, (size.w, size.h)));
                };
                let (x, y) = (area.x.clamp(0, whole.w), area.y.clamp(0, whole.h));
                let w = area.w.min(whole.w - x);
                let h = area.h.min(whole.h - y);
                if w <= 0 || h <= 0 {
                    return None;
                }
                let pixels = |v: i32| ((f64::from(v) * scale).round() as i32).max(1);
                let rect = Rect::new(whole.x + x, whole.y + y, w, h);
                Some((rect, scale, (pixels(w), pixels(h))))
            }
            Source::Window(id) => {
                let win = &self.windows[self.index(*id)?];
                let frame = win.frame();
                if !win.mapped || frame.w <= 0 || frame.h <= 0 {
                    return None;
                }
                let (x, y) = frame.middle();
                let on = self.output_at(x, y)?;
                let scale = on.current_scale().fractional_scale();
                let pixels = |v: i32| ((f64::from(v) * scale).round() as i32).max(1);
                Some((frame, scale, (pixels(frame.w), pixels(frame.h))))
            }
            Source::Nothing => None,
        }
    }

    /// Takes the pictures whose time has come.
    pub fn serve_captures(&mut self) {
        if self.captures.wanted.is_empty() {
            return;
        }
        let drawn = self.captures.drawn;
        let all = std::mem::take(&mut self.captures.wanted);
        for wanted in all {
            let alive = match &wanted.frame {
                Frame::Ext(it) => it.is_alive(),
                Frame::Wlr(it) => it.is_alive(),
            };
            if !alive || !wanted.buffer.is_alive() {
                continue;
            }
            let gone = self.extent(&wanted.source).is_none();
            if !gone && wanted.after.is_some_and(|after| drawn <= after) {
                self.captures.wanted.push(wanted);
                continue;
            }
            self.serve(wanted);
        }
    }

    fn serve(&mut self, wanted: Wanted) {
        let Some((rect, scale, size)) = self.extent(&wanted.source) else {
            match &wanted.frame {
                Frame::Ext(it) => {
                    it.failed(ext_frame::FailureReason::Stopped);
                    if let Some(data) = it.data::<ExtFrameData>() {
                        data.session.stopped();
                    }
                }
                Frame::Wlr(it) => it.failed(),
            }
            return;
        };
        if let Frame::Ext(it) = &wanted.frame
            && let Some(data) = it.data::<ExtFrameData>()
        {
            // A window that grew: the buffer is of the size before.
            let session = data.session.data::<Session>().unwrap();
            if *session.size.lock().unwrap() != size {
                self.describe(&data.session);
                it.failed(ext_frame::FailureReason::BufferConstraints);
                return;
            }
            *session.seen.lock().unwrap() = Some(self.captures.drawn);
        }
        if let Err(err) = self.take(&wanted, rect, scale, size) {
            log::warn!("a picture for process {}: {err:#}", wanted.pid);
            match &wanted.frame {
                Frame::Ext(it) => it.failed(ext_frame::FailureReason::Unknown),
                Frame::Wlr(it) => it.failed(),
            }
            return;
        }
        let now: Duration = smithay::utils::Clock::<smithay::utils::Monotonic>::new()
            .now()
            .into();
        let (high, low) = ((now.as_secs() >> 32) as u32, now.as_secs() as u32);
        let nanos = now.subsec_nanos();
        let (w, h) = size;
        match &wanted.frame {
            Frame::Ext(it) => {
                it.transform(wl_output::Transform::Normal);
                it.damage(0, 0, w, h);
                it.presentation_time(high, low, nanos);
                it.ready();
            }
            Frame::Wlr(it) => {
                it.flags(wlr_frame::Flags::empty());
                if wanted.after.is_some() {
                    it.damage(0, 0, w as u32, h as u32);
                }
                it.ready(high, low, nanos);
            }
        }
        self.tell_of(wanted.pid, &wanted.source);
    }

    fn take(
        &mut self,
        wanted: &Wanted,
        rect: Rect,
        scale: f64,
        size: (i32, i32),
    ) -> anyhow::Result<()> {
        let window = match &wanted.source {
            Source::Window(id) => self.index(*id),
            _ => None,
        };
        anyhow::ensure!(
            window.is_none() || !self.is_locked(),
            "the screen is locked"
        );
        let view = View {
            rect,
            scale,
            cursor: wanted.cursor,
            effects: window.is_none(),
            shadows: window.is_none(),
            aside: true,
        };
        let backend = self.backend.take();
        let mut backend = backend.ok_or(anyhow::anyhow!("nothing draws yet"))?;
        let renderer = backend.renderer();
        let elements = match window {
            Some(index) => {
                let mut elements = Vec::new();
                if wanted.cursor {
                    self.cursor_elements(renderer, &view, &mut elements);
                }
                self.window_elements(renderer, &view, index, &mut elements);
                elements
            }
            None => self.elements(renderer, &view),
        };
        let done = draw_into(renderer, &elements, size, &wanted.buffer);
        self.backend = Some(backend);
        done
    }

    fn tell_of(&mut self, pid: i32, source: &Source) {
        let window = match source {
            Source::Window(id) => Some(*id),
            _ => None,
        };
        let told = &mut self.captures.told;
        told.retain(|(.., at)| at.elapsed() < TELL);
        if told.iter().any(|(p, w, _)| (*p, *w) == (pid, window)) {
            return;
        }
        told.push((pid, window, Instant::now()));
        let whom = match window.and_then(|id| self.index(id)) {
            Some(index) => {
                let win = &self.windows[index];
                Whom::App {
                    pid: Paw::pid(&win.surface()).unwrap_or(0) as u32,
                    name: win.names().0,
                }
            }
            None => Whom::Everything,
        };
        self.hub.send(&ipc::Event::Activity(Report {
            who: paw_x11::process::party(pid as u32),
            deed: Deed::Look,
            whom,
            way: Way::Wayland,
        }));
    }

    /// Says what buffers a session's pictures go into.
    fn describe(&mut self, session: &ExtSession) {
        let data = session.data::<Session>().unwrap();
        let Some((_, _, size)) = self.extent(&data.source) else {
            session.stopped();
            return;
        };
        *data.size.lock().unwrap() = size;
        session.buffer_size(size.0 as u32, size.1 as u32);
        session.shm_format(wl_shm::Format::Xrgb8888);
        session.shm_format(wl_shm::Format::Argb8888);
        if let Some((device, modifiers)) = &self.gpu_buffers {
            session.dmabuf_device(device.to_ne_bytes().to_vec());
            let modifiers: Vec<u8> = modifiers.iter().flat_map(|m| m.to_ne_bytes()).collect();
            session.dmabuf_format(Fourcc::Xrgb8888 as u32, modifiers);
        }
        session.done();
    }

    fn want(&mut self, wanted: Wanted) {
        self.captures.wanted.push(wanted);
    }

    /// Tells the list of windows apps can choose from, for sharing one.
    pub fn list_windows(&mut self) {
        for index in 0..self.windows.len() {
            let win = &self.windows[index];
            let (title, app) = win.names();
            if !win.mapped {
                continue;
            }
            match &win.listed {
                None => {
                    let handle = (self.protocols.window_list).new_toplevel::<Paw>(title, app);
                    let id = win.id;
                    handle.user_data().insert_if_missing_threadsafe(|| id);
                    self.windows[index].listed = Some(handle);
                }
                Some(handle) => {
                    if handle.title() != title || handle.app_id() != app {
                        handle.send_title(&title);
                        handle.send_app_id(&app);
                        handle.send_done();
                    }
                }
            }
        }
    }
}

/// Draws elements into a buffer in video memory.
fn draw_dmabuf(
    renderer: &mut GlesRenderer,
    elements: &[Element],
    size: (i32, i32),
    dmabuf: &mut Dmabuf,
) -> anyhow::Result<()> {
    let is = dmabuf.size();
    anyhow::ensure!((is.w, is.h) == size, "a buffer of another size");
    let mut target = renderer.bind(dmabuf)?;
    let mut tracker = OutputDamageTracker::new(size, 1., Transform::Normal);
    let drawn = tracker
        .render_output(renderer, &mut target, 0, elements, GROUND)
        .map_err(|err| anyhow::anyhow!("drawing into a buffer: {err}"))?;
    // The app may read it as soon as it is told.
    let _ = drawn.sync.wait();
    Ok(())
}

/// Draws elements into an app's buffer.
fn draw_into(
    renderer: &mut GlesRenderer,
    elements: &[Element],
    size: (i32, i32),
    buffer: &WlBuffer,
) -> anyhow::Result<()> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        return draw_dmabuf(renderer, elements, size, &mut dmabuf.clone());
    }
    let (w, h) = (size.0 as usize, size.1 as usize);
    let fits = with_buffer_contents(buffer, |_, len, it| {
        let format = matches!(
            it.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888
        );
        let (offset, stride) = (it.offset.max(0) as usize, it.stride.max(0) as usize);
        let inside = (offset + stride * (h - 1) + w * 4) <= len;
        format && (it.width, it.height) == size && it.offset >= 0 && stride >= w * 4 && inside
    })?;
    anyhow::ensure!(fits, "a buffer of another size or format");
    let pixels = shoot(renderer, elements, size, GROUND)?;
    with_buffer_contents_mut(buffer, |to, _, it| {
        for (y, row) in pixels.chunks_exact(w * 4).enumerate() {
            // SAFETY: checked above that the rows are inside the pool.
            unsafe {
                let at = to.add(it.offset as usize + y * it.stride as usize);
                std::ptr::copy_nonoverlapping(row.as_ptr(), at, row.len());
            }
        }
    })?;
    Ok(())
}

// ext-image-capture-source.

/// Managers with nothing to say when bound.
macro_rules! plain_global {
    ($($manager:ty),*) => {$(
        impl GlobalDispatch<$manager, ()> for Paw {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                new: New<$manager>,
                _: &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(new, ());
            }
        }
    )*};
}
plain_global!(OutputSources, WindowSources, ExtManager, WlrManager);

impl Dispatch<OutputSources, ()> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &OutputSources,
        request: output_sources::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let output_sources::Request::CreateSource { source, output } = request {
            init.init(source, source_of_output(&output, None));
        }
    }
}

impl Dispatch<WindowSources, ()> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WindowSources,
        request: window_sources::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let window_sources::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let handle = ForeignToplevelHandle::from_resource(&toplevel_handle);
            let id = handle.and_then(|h| h.user_data().get::<u64>().copied());
            init.init(source, id.map_or(Source::Nothing, Source::Window));
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, Source> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ExtImageCaptureSourceV1,
        _: ext_image_capture_source_v1::Request,
        _: &Source,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// ext-image-copy-capture.

impl Dispatch<ExtManager, ()> for Paw {
    fn request(
        paw: &mut Self,
        _: &Client,
        _: &ExtManager,
        request: ext_manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let session = |source: &ExtImageCaptureSourceV1, cursor| Session {
            source: source.data::<Source>().cloned().unwrap_or(Source::Nothing),
            cursor,
            seen: Mutex::new(None),
            size: Mutex::default(),
        };
        match request {
            ext_manager::Request::CreateSession {
                session: new,
                source,
                options,
            } => {
                let cursor = options
                    .into_result()
                    .is_ok_and(|o| o.contains(ext_manager::Options::PaintCursors));
                let session = init.init(new, session(&source, cursor));
                paw.describe(&session);
            }
            // The pointer apart from the picture: never on it, as far as
            // they are told. They can have it painted instead.
            ext_manager::Request::CreatePointerCursorSession { session, .. } => {
                init.init(session, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<CursorSession, ()> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &CursorSession,
        request: cursor_session::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let cursor_session::Request::GetCaptureSession { session } = request {
            let nothing = Session {
                source: Source::Nothing,
                cursor: false,
                seen: Mutex::new(None),
                size: Mutex::default(),
            };
            init.init(session, nothing).stopped();
        }
    }
}

impl Dispatch<ExtSession, Session> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        session: &ExtSession,
        request: ext_session::Request,
        _: &Session,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let ext_session::Request::CreateFrame { frame } = request {
            let data = ExtFrameData {
                session: session.clone(),
                state: Mutex::default(),
            };
            init.init(frame, data);
        }
    }
}

impl Dispatch<ExtFrame, ExtFrameData> for Paw {
    fn request(
        paw: &mut Self,
        client: &Client,
        frame: &ExtFrame,
        request: ext_frame::Request,
        data: &ExtFrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let mut state = data.state.lock().unwrap();
        let used = || {
            let error = ext_frame::Error::AlreadyCaptured;
            frame.post_error(error, "the frame was captured already");
        };
        match request {
            ext_frame::Request::AttachBuffer { buffer } => {
                if state.used {
                    return used();
                }
                state.buffer = Some(buffer);
            }
            ext_frame::Request::Capture => {
                if std::mem::replace(&mut state.used, true) {
                    return used();
                }
                let Some(buffer) = state.buffer.take() else {
                    let error = ext_frame::Error::NoBuffer;
                    return frame.post_error(error, "no buffer was attached");
                };
                let session = data.session.data::<Session>().unwrap();
                paw.want(Wanted {
                    frame: Frame::Ext(frame.clone()),
                    buffer,
                    source: session.source.clone(),
                    cursor: session.cursor,
                    after: *session.seen.lock().unwrap(),
                    pid: pid_of(client),
                });
            }
            _ => {}
        }
    }

    fn destroyed(paw: &mut Self, _: ClientId, frame: &ExtFrame, _: &ExtFrameData) {
        let is = |w: &Wanted| matches!(&w.frame, Frame::Ext(f) if f == frame);
        paw.captures.wanted.retain(|w| !is(w));
    }
}

// wlr-screencopy.

impl Dispatch<WlrManager, ()> for Paw {
    fn request(
        paw: &mut Self,
        _: &Client,
        _: &WlrManager,
        request: wlr_manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let (new, cursor, source) = match request {
            wlr_manager::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, source_of_output(&output, None)),
            wlr_manager::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let area = Rect::new(x, y, width, height);
                (frame, overlay_cursor, source_of_output(&output, Some(area)))
            }
            _ => return,
        };
        let extent = paw.extent(&source);
        let frame = init.init(
            new,
            WlrFrameData {
                source,
                cursor: cursor != 0,
                used: Mutex::new(false),
            },
        );
        let Some((_, _, (w, h))) = extent else {
            frame.failed();
            return;
        };
        let (w, h) = (w as u32, h as u32);
        frame.buffer(wl_shm::Format::Xrgb8888, w, h, w * 4);
        if frame.version() >= 3 {
            if paw.gpu_buffers.is_some() {
                frame.linux_dmabuf(Fourcc::Xrgb8888 as u32, w, h);
            }
            frame.buffer_done();
        }
    }
}

impl Dispatch<WlrFrame, WlrFrameData> for Paw {
    fn request(
        paw: &mut Self,
        client: &Client,
        frame: &WlrFrame,
        request: wlr_frame::Request,
        data: &WlrFrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (buffer, after) = match request {
            wlr_frame::Request::Copy { buffer } => (buffer, None),
            wlr_frame::Request::CopyWithDamage { buffer } => (buffer, Some(paw.captures.drawn)),
            _ => return,
        };
        if std::mem::replace(&mut *data.used.lock().unwrap(), true) {
            let error = wlr_frame::Error::AlreadyUsed;
            frame.post_error(error, "the frame was used already");
            return;
        }
        // Nothing says which was its last: the first comes at once.
        let pid = pid_of(client);
        let new = !(paw.captures.told.iter()).any(|(p, ..)| *p == pid);
        paw.want(Wanted {
            frame: Frame::Wlr(frame.clone()),
            buffer,
            source: data.source.clone(),
            cursor: data.cursor,
            after: after.filter(|_| !new),
            pid,
        });
    }

    fn destroyed(paw: &mut Self, _: ClientId, frame: &WlrFrame, _: &WlrFrameData) {
        let is = |w: &Wanted| matches!(&w.frame, Frame::Wlr(f) if f == frame);
        paw.captures.wanted.retain(|w| !is(w));
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use smithay::backend::allocator::Allocator as _;
    use smithay::backend::allocator::dmabuf::AsDmabuf as _;
    use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
    use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
    use smithay::backend::renderer::ExportMem as _;
    use smithay::utils::Rectangle;

    use super::*;

    /// Buffers in video memory, as browsers want them. Only with a GPU.
    #[test]
    fn a_picture_into_video_memory() {
        for device in EGLDevice::enumerate().into_iter().flatten() {
            let Ok(Some(node)) = device.try_get_render_node() else {
                continue;
            };
            let path = node.dev_path().unwrap();
            // SAFETY: used on this thread only.
            let renderer = unsafe {
                let display = EGLDisplay::new(device).unwrap();
                GlesRenderer::new(EGLContext::new(&display).unwrap())
            };
            let mut renderer = renderer.unwrap();
            let formats = renderer.egl_context().dmabuf_render_formats();
            let plain = formats.iter().filter(|f| f.code == Fourcc::Xrgb8888);
            let modifiers: Vec<_> = plain.map(|f| f.modifier).collect();
            let file = File::options().read(true).write(true).open(&path);
            let Ok(gbm) = file.and_then(GbmDevice::new) else {
                continue;
            };
            let mut allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING);
            let buffer = allocator.create_buffer(64, 32, Fourcc::Xrgb8888, &modifiers);
            let mut dmabuf = match buffer {
                Ok(buffer) => buffer.export().unwrap(),
                Err(err) => {
                    println!("{path:?}: no buffers of {modifiers:?}: {err}");
                    continue;
                }
            };
            println!("{path:?}: {modifiers:?}");
            draw_dmabuf(&mut renderer, &[], (64, 32), &mut dmabuf).unwrap();
            let target = renderer.bind(&mut dmabuf).unwrap();
            let area = Rectangle::from_size((64, 32).into());
            let mapping = renderer
                .copy_framebuffer(&target, area, Fourcc::Abgr8888)
                .unwrap();
            let pixels = renderer.map_texture(&mapping).unwrap();
            assert_eq!(pixels[..3], [23, 23, 28]);
        }
    }
}
