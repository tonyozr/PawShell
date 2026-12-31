//! No display at all: outputs that are only drawn when a picture is taken
//! of them. Apps run as they would (their frames are paced), input comes
//! over the shell's socket. For tests.

use std::time::Duration;

use smithay::backend::egl::{EGLContext, EGLDevice, EGLDisplay};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::Transform;

use super::{Backend, plain};
use crate::state::Paw;

pub struct Headless {
    renderer: GlesRenderer,
}

impl Headless {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        &mut self.renderer
    }
}

fn renderer() -> anyhow::Result<GlesRenderer> {
    let mut last = anyhow::anyhow!("EGL has no devices");
    for device in EGLDevice::enumerate()? {
        // SAFETY: the display and its context are used on this thread only.
        let made = unsafe {
            EGLDisplay::new(device)
                .and_then(|display| EGLContext::new(&display))
                .map_err(anyhow::Error::from)
                .and_then(|context| Ok(GlesRenderer::new(context)?))
        };
        match made {
            Ok(renderer) => return Ok(renderer),
            Err(err) => last = err,
        }
    }
    Err(last)
}

pub fn start(
    paw: &mut Paw,
    events: &EventLoop<'static, Paw>,
    sizes: &[(i32, i32)],
) -> anyhow::Result<()> {
    let mut renderer = renderer()?;
    for (i, size) in sizes.iter().enumerate() {
        let id = i as u32 + 1;
        let (physical, mode) = plain((*size).into());
        paw.add_display(
            id,
            format!("HEADLESS-{id}"),
            physical,
            mode,
            Transform::Normal,
        );
    }
    paw.offer_buffers(&mut renderer);
    paw.backend = Some(Backend::Headless(Box::new(Headless { renderer })));
    let tick = Duration::from_millis(16);
    events
        .handle()
        .insert_source(Timer::from_duration(tick), move |_, _, paw| {
            if std::mem::take(&mut paw.dirty) {
                let displays = paw.displays.iter().map(|d| d.output.clone());
                for output in displays.collect::<Vec<_>>() {
                    paw.send_frames(&output);
                }
            }
            TimeoutAction::ToDuration(tick)
        })
        .map_err(|err| anyhow::anyhow!("a timer: {err}"))?;
    Ok(())
}
