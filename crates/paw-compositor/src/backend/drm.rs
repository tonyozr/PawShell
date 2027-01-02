//! The machine's own displays (KMS) and input devices (libinput), given to
//! us by seatd or logind (libseat), so without root.
//!
//! One GPU draws and shows: the one the machine started with.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use smithay::backend::allocator::Fourcc;
use smithay::backend::allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice};
use smithay::backend::drm::compositor::FrameFlags;
use smithay::backend::drm::exporter::gbm::GbmFramebufferExporter;
use smithay::backend::drm::output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements};
use smithay::backend::drm::{DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, NodeType};
use smithay::backend::egl::context::ContextPriority;
use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::input::InputEvent;
use smithay::backend::libinput::{LibinputInputBackend, LibinputSessionInterface};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::session::libseat::LibSeatSession;
use smithay::backend::session::{Event as SessionEvent, Session};
use smithay::backend::udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu};
use smithay::input::keyboard::LedState;
use smithay::output::{Mode, Output, PhysicalProperties};
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::drm::control::{Device as _, ModeTypeFlags, connector, crtc};
use smithay::reexports::input::{Device as InputDevice, DeviceCapability, Libinput};
use smithay::reexports::rustix::fs::OFlags;
use smithay::utils::{DeviceFd, Transform};

use super::Backend;
use crate::render::{Element, GROUND, View};
use crate::state::Paw;

type Manager = DrmOutputManager<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    (),
    DrmDeviceFd,
>;
type Shown =
    DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// A display that is on.
struct Head {
    output: Output,
    connector: connector::Handle,
    shown: Shown,
    /// Something of it changed.
    stale: bool,
    /// A frame is on its way to the display.
    pending: bool,
}

pub struct Drm {
    session: LibSeatSession,
    renderer: GlesRenderer,
    manager: Manager,
    heads: HashMap<crtc::Handle, Head>,
    keyboards: Vec<InputDevice>,
    /// Another session has the displays now.
    away: bool,
    next_id: u32,
}

impl Drm {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }

    pub fn change_vt(&mut self, number: i32) {
        if let Err(err) = self.session.change_vt(number) {
            log::warn!("terminal {number}: {err}");
        }
    }

    pub fn set_leds(&mut self, leds: LedState) {
        for keyboard in &mut self.keyboards {
            keyboard.led_update(leds.into());
        }
    }
}

/// The GPU to use: the one named by hand, the one the machine started with,
/// or any.
fn find_gpu(seat: &str) -> anyhow::Result<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("PAWLAND_GPU") {
        return Ok(path.into());
    }
    if let Some(path) = primary_gpu(seat)? {
        return Ok(path);
    }
    let mut all = all_gpus(seat)?.into_iter();
    all.next()
        .ok_or(anyhow::anyhow!("no display device on {seat}"))
}

/// A name for libinput's settings: "1" or "0"; not set, the default.
fn wanted(name: &str, default: bool) -> bool {
    std::env::var(name).map_or(default, |v| v == "1" || v == "true")
}

fn set_up(device: &mut InputDevice) {
    // A touchpad.
    if device.config_tap_finger_count() > 0 {
        let _ = device.config_tap_set_enabled(wanted("PAWLAND_TAP", true));
        let natural = wanted("PAWLAND_NATURAL_SCROLL", true);
        let _ = device.config_scroll_set_natural_scroll_enabled(natural);
    } else if device.config_scroll_has_natural_scroll() {
        let natural = wanted("PAWLAND_MOUSE_NATURAL_SCROLL", false);
        let _ = device.config_scroll_set_natural_scroll_enabled(natural);
    }
}

pub fn start(paw: &mut Paw, events: &EventLoop<'static, Paw>) -> anyhow::Result<()> {
    let handle = events.handle();
    let failed = |what: &str, err: String| anyhow::anyhow!("{what}: {err}");
    let (mut session, notifier) = LibSeatSession::new().map_err(|err| {
        failed(
            "no seat (start this from a text terminal or the login screen)",
            err.to_string(),
        )
    })?;
    let seat = session.seat();
    let path = find_gpu(&seat)?;
    log::info!("displays of {}", path.display());
    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK;
    let fd = session
        .open(Path::new(&path), flags)
        .map_err(|err| failed("opening the display device", err.to_string()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (device, vblanks) = DrmDevice::new(fd.clone(), true)?;
    let gbm = GbmDevice::new(fd)?;
    // SAFETY: the display and its context are used on this thread only.
    let (renderer, node) = unsafe {
        let display = EGLDisplay::new(gbm.clone())?;
        let node = EGLDevice::device_for_display(&display)
            .and_then(|d| d.try_get_render_node())
            .ok()
            .flatten();
        let context = EGLContext::new_with_priority(&display, ContextPriority::High)?;
        (GlesRenderer::new(context)?, node)
    };
    let own = DrmNode::from_path(&path)?;
    let own_render = own.node_with_type(NodeType::Render).and_then(Result::ok);
    let formats: Vec<_> = {
        let all = renderer.egl_context().dmabuf_render_formats();
        all.iter().copied().collect()
    };
    let manager = DrmOutputManager::new(
        device,
        GbmAllocator::new(
            gbm.clone(),
            GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
        ),
        GbmFramebufferExporter::new(gbm.clone(), node.or(own_render)),
        Some(gbm),
        [Fourcc::Xrgb8888, Fourcc::Argb8888, Fourcc::Abgr8888],
        formats,
    );
    let mut drm = Box::new(Drm {
        session: session.clone(),
        renderer,
        manager,
        heads: HashMap::new(),
        keyboards: Vec::new(),
        away: false,
        next_id: 1,
    });
    paw.offer_buffers(&mut drm.renderer);
    paw.scan(&mut drm);
    anyhow::ensure!(!drm.heads.is_empty(), "no display is connected");
    paw.backend = Some(Backend::Drm(drm));
    paw.dirty = true;

    let mut input =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.into());
    input
        .udev_assign_seat(&seat)
        .map_err(|()| anyhow::anyhow!("no input devices of {seat}"))?;
    let inserted = handle.insert_source(
        LibinputInputBackend::new(input.clone()),
        |mut event, _, paw| {
            paw.know_device(&mut event);
            paw.process_input(event);
        },
    );
    inserted.map_err(|err| failed("input devices", err.to_string()))?;
    let inserted = handle.insert_source(vblanks, |event, _, paw| match event {
        DrmEvent::VBlank(crtc) => paw.on_display(crtc),
        DrmEvent::Error(err) => log::warn!("the display device: {err}"),
    });
    inserted.map_err(|err| failed("display events", err.to_string()))?;
    let inserted = handle.insert_source(notifier, move |event, _, paw| match event {
        SessionEvent::PauseSession => {
            input.suspend();
            paw.leave_displays();
        }
        SessionEvent::ActivateSession => {
            if input.resume().is_err() {
                log::warn!("input devices did not come back");
            }
            paw.back_on_displays();
        }
    });
    inserted.map_err(|err| failed("the seat", err.to_string()))?;
    let udev = UdevBackend::new(&seat)?;
    let inserted = handle.insert_source(udev, move |event, _, paw| {
        if let UdevEvent::Changed { device_id } = event
            && device_id == own.dev_id()
        {
            paw.with_displays(Paw::scan);
        }
    });
    inserted.map_err(|err| failed("display changes", err.to_string()))?;
    Ok(())
}

impl Paw {
    /// The displays aside, for work on both.
    fn with_displays(&mut self, work: impl FnOnce(&mut Self, &mut Drm)) {
        match self.backend.take() {
            Some(Backend::Drm(mut drm)) => {
                work(self, &mut drm);
                self.backend = Some(Backend::Drm(drm));
            }
            other => self.backend = other,
        }
    }

    fn know_device(&mut self, event: &mut InputEvent<LibinputInputBackend>) {
        // A touchpad, as libinput has it: what makes gestures.
        let gestures = |d: &InputDevice| d.has_capability(DeviceCapability::Gesture);
        let touchpads = &mut self.input.touchpads;
        match &*event {
            InputEvent::DeviceAdded { device } if gestures(device) => {
                *touchpads += 1;
                self.changed = true;
            }
            InputEvent::DeviceRemoved { device } if gestures(device) => {
                *touchpads = touchpads.saturating_sub(1);
                self.changed = true;
            }
            _ => {}
        }
        let leds = self.seat.get_keyboard().map(|k| k.led_state());
        let Some(Backend::Drm(drm)) = &mut self.backend else {
            return;
        };
        match event {
            InputEvent::DeviceAdded { device } => {
                set_up(device);
                if device.has_capability(DeviceCapability::Keyboard) {
                    if let Some(leds) = leds {
                        device.led_update(leds.into());
                    }
                    drm.keyboards.push(device.clone());
                }
            }
            InputEvent::DeviceRemoved { device } => drm.keyboards.retain(|k| k != device),
            _ => {}
        }
    }

    /// Displays that were connected are turned on, those gone forgotten.
    fn scan(&mut self, drm: &mut Drm) {
        if drm.away {
            return;
        }
        let device = drm.manager.device();
        let resources = match device.resource_handles() {
            Ok(resources) => resources,
            Err(err) => {
                log::warn!("displays: {err}");
                return;
            }
        };
        let connected: Vec<connector::Info> = (resources.connectors().iter())
            .filter_map(|c| device.get_connector(*c, true).ok())
            .filter(|c| c.state() == connector::State::Connected && !c.modes().is_empty())
            .collect();
        let gone: Vec<crtc::Handle> = (drm.heads.iter())
            .filter(|(_, h)| !connected.iter().any(|c| c.handle() == h.connector))
            .map(|(crtc, _)| *crtc)
            .collect();
        for crtc in gone {
            if let Some(head) = drm.heads.remove(&crtc) {
                log::info!("display {} is gone", head.output.name());
                drop(head.shown);
                self.remove_display(&head.output);
            }
        }
        for connector in connected {
            if drm
                .heads
                .values()
                .any(|h| h.connector == connector.handle())
            {
                continue;
            }
            let device = drm.manager.device();
            let encoders = connector.encoders().iter();
            let crtc = encoders
                .filter_map(|e| device.get_encoder(*e).ok())
                .flat_map(|e| resources.filter_crtcs(e.possible_crtcs()))
                .find(|crtc| !drm.heads.contains_key(crtc));
            let Some(crtc) = crtc else {
                log::warn!("no more displays can be driven at once");
                continue;
            };
            if let Err(err) = self.turn_on(drm, &connector, crtc) {
                log::warn!("a display: {err:#}");
            }
        }
    }

    fn turn_on(
        &mut self,
        drm: &mut Drm,
        connector: &connector::Info,
        crtc: crtc::Handle,
    ) -> anyhow::Result<()> {
        let modes = connector.modes();
        let preferred = |m: &&smithay::reexports::drm::control::Mode| {
            m.mode_type().contains(ModeTypeFlags::PREFERRED)
        };
        let mode = *(modes.iter().find(preferred).or(modes.first()))
            .ok_or(anyhow::anyhow!("it has no modes"))?;
        let kind = connector.interface().as_str();
        let name = format!("{kind}-{}", connector.interface_id());
        let (w, h) = connector.size().unwrap_or((0, 0));
        let physical = PhysicalProperties {
            size: (w as i32, h as i32).into(),
            subpixel: connector.subpixel().into(),
            make: "Unknown".into(),
            model: name.clone(),
        };
        let shows = Mode::from(mode);
        log::info!("display {name}: {}x{}", shows.size.w, shows.size.h);
        let id = drm.next_id;
        drm.next_id += 1;
        let output = self.add_display(id, name, physical, shows, Transform::Normal);
        let made = drm.manager.initialize_output::<_, Element>(
            crtc,
            mode,
            &[connector.handle()],
            &output,
            None,
            &mut drm.renderer,
            &DrmOutputRenderElements::default(),
        );
        let shown = match made {
            Ok(shown) => shown,
            Err(err) => {
                self.remove_display(&output);
                anyhow::bail!("{err}");
            }
        };
        let head = Head {
            output,
            connector: connector.handle(),
            shown,
            stale: true,
            pending: false,
        };
        drm.heads.insert(crtc, head);
        Ok(())
    }

    /// A frame is on the display.
    fn on_display(&mut self, crtc: crtc::Handle) {
        self.with_displays(|_, drm| {
            if let Some(head) = drm.heads.get_mut(&crtc) {
                head.pending = false;
                if let Err(err) = head.shown.frame_submitted() {
                    log::warn!("display {}: {err}", head.output.name());
                    head.stale = true;
                }
            }
        });
    }

    fn leave_displays(&mut self) {
        self.with_displays(|_, drm| {
            drm.away = true;
            drm.manager.pause();
        });
    }

    fn back_on_displays(&mut self) {
        self.with_displays(|paw, drm| {
            drm.away = false;
            if let Err(err) = drm.manager.activate(false) {
                log::error!("the displays did not come back: {err}");
            }
            for head in drm.heads.values_mut() {
                head.pending = false;
                head.stale = true;
                head.shown.reset_buffers();
            }
            // Some may have come or gone meanwhile.
            paw.scan(drm);
        });
    }

    /// Draws the displays that need it and are done with their last frame.
    pub fn draw_displays(&mut self) {
        if !matches!(self.backend, Some(Backend::Drm(_))) {
            return;
        }
        let dirty = std::mem::take(&mut self.dirty);
        self.with_displays(|paw, drm| {
            let Drm {
                renderer, heads, ..
            } = drm;
            for head in heads.values_mut() {
                head.stale |= dirty;
                if drm.away || head.pending || !std::mem::take(&mut head.stale) {
                    continue;
                }
                match paw.draw_display(renderer, head) {
                    Ok(true) => {
                        head.pending = true;
                        paw.send_frames(&head.output);
                    }
                    // Nothing to see: apps still go on, at the display's
                    // pace.
                    Ok(false) => paw.send_frames_later(&head.output),
                    Err(err) => {
                        log::warn!("display {}: {err:#}", head.output.name());
                        paw.send_frames_later(&head.output);
                    }
                }
            }
        });
    }

    /// True when a frame is on its way.
    fn draw_display(
        &mut self,
        renderer: &mut GlesRenderer,
        head: &mut Head,
    ) -> anyhow::Result<bool> {
        let view = View {
            rect: Paw::output_rect(&head.output),
            scale: head.output.current_scale().fractional_scale(),
            cursor: true,
            effects: true,
            shadows: true,
            aside: false,
        };
        let elements = self.elements(renderer, &view);
        // Planes save the GPU work; some drivers do them badly.
        let flags = if wanted("PAWLAND_NO_PLANES", false) {
            FrameFlags::empty()
        } else {
            FrameFlags::DEFAULT
        };
        let frame = head
            .shown
            .render_frame(renderer, &elements, GROUND, flags)
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        if frame.is_empty {
            return Ok(false);
        }
        if frame.needs_sync()
            && let smithay::backend::drm::compositor::PrimaryPlaneElement::Swapchain(element) =
                &frame.primary_element
        {
            let _ = element.sync.wait();
        }
        drop(frame);
        head.shown.queue_frame(())?;
        Ok(true)
    }

    fn send_frames_later(&mut self, output: &Output) {
        let hertz = output
            .current_mode()
            .map_or(60_000, |m| m.refresh.max(1000));
        let after = Duration::from_micros(1_000_000_000 / hertz as u64);
        let output = output.clone();
        let timer = Timer::from_duration(after);
        let _ = self.handle.insert_source(timer, move |_, _, paw| {
            paw.send_frames(&output);
            TimeoutAction::Drop
        });
    }
}
