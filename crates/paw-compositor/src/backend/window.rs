//! In a window: to try PawShell's Wayland session from another one.

use std::time::Duration;

use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::winit::{self, WinitEvent, WinitGraphicsBackend};
use smithay::output::Output;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::winit::dpi::LogicalSize;
use smithay::reexports::winit::window::Window as WinitWindow;
use smithay::utils::Transform;

use super::{Backend, plain};
use crate::render::{GROUND, View};
use crate::state::Paw;

pub struct Window {
    graphics: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    tracker: OutputDamageTracker,
}

impl Window {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        self.graphics.renderer()
    }
}

pub fn start(
    paw: &mut Paw,
    events: &EventLoop<'static, Paw>,
    size: (i32, i32),
) -> anyhow::Result<()> {
    let attributes = WinitWindow::default_attributes()
        .with_title("PawShell")
        .with_inner_size(LogicalSize::new(size.0, size.1));
    let (mut graphics, source) = winit::init_from_attributes::<GlesRenderer>(attributes)
        .map_err(|err| anyhow::anyhow!("a window to draw in: {err}"))?;
    // The outer desktop's cursor would be over ours.
    graphics.window().set_cursor_visible(false);
    let (physical, mode) = plain(graphics.window_size());
    let flipped = Transform::Flipped180;
    let output = paw.add_display(1, "WINDOW-1".into(), physical, mode, flipped);
    paw.offer_buffers(graphics.renderer());
    let tracker = OutputDamageTracker::from_output(&output);
    graphics.window().request_redraw();
    paw.backend = Some(Backend::Window(Box::new(Window {
        graphics,
        output,
        tracker,
    })));
    events
        .handle()
        .insert_source(source, |event, _, paw| match event {
            WinitEvent::Resized { size, .. } => {
                let (_, mode) = plain(size);
                paw.display_resized(0, mode);
            }
            WinitEvent::Input(event) => paw.process_input(event),
            WinitEvent::Redraw => paw.draw_window(),
            WinitEvent::CloseRequested => paw.signal.stop(),
            WinitEvent::Focus(_) => {}
        })
        .map_err(|err| anyhow::anyhow!("the window's events: {err}"))?;
    Ok(())
}

impl Paw {
    fn draw_window(&mut self) {
        let Some(Backend::Window(mut it)) = self.backend.take() else {
            return;
        };
        if std::mem::take(&mut self.dirty) {
            if let Err(err) = self.draw_into(&mut it) {
                log::warn!("drawing: {err:#}");
            }
            self.send_frames(&it.output);
        } else {
            std::thread::sleep(Duration::from_millis(4));
        }
        it.graphics.window().request_redraw();
        self.backend = Some(Backend::Window(it));
    }

    fn draw_into(&mut self, it: &mut Window) -> anyhow::Result<()> {
        let view = View {
            rect: Paw::output_rect(&it.output),
            scale: it.output.current_scale().fractional_scale(),
            cursor: true,
            effects: true,
            shadows: true,
            aside: false,
        };
        let elements = self.elements(it.graphics.renderer(), &view);
        let age = it.graphics.buffer_age().unwrap_or(0);
        let damage = {
            let (renderer, mut target) = it.graphics.bind()?;
            let drawn = it
                .tracker
                .render_output(renderer, &mut target, age, &elements, GROUND)
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            drawn.damage.cloned()
        };
        if let Some(damage) = damage {
            it.graphics.submit(Some(&damage))?;
        }
        Ok(())
    }
}
