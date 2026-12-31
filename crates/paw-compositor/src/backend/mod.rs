//! Where the picture goes and the input comes from.

pub mod drm;
pub mod headless;
pub mod window;

use smithay::backend::allocator::format::FormatSet;
use smithay::backend::egl::EGLDevice;
use smithay::backend::renderer::ImportDma;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::{Mode, PhysicalProperties, Subpixel};
use smithay::utils::{Physical, Size};
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;

use crate::state::Paw;

pub enum Backend {
    /// In a window on another desktop.
    Window(Box<window::Window>),
    /// Nowhere: for tests, which take pictures of it.
    Headless(Box<headless::Headless>),
    /// The machine's own displays.
    Drm(Box<drm::Drm>),
}

impl Backend {
    pub fn renderer(&mut self) -> &mut GlesRenderer {
        match self {
            Backend::Window(it) => it.renderer(),
            Backend::Headless(it) => it.renderer(),
            Backend::Drm(it) => it.renderer(),
        }
    }

    pub fn is_headless(&self) -> bool {
        matches!(self, Backend::Headless(_))
    }

    pub fn change_vt(&mut self, number: i32) {
        if let Backend::Drm(it) = self {
            it.change_vt(number);
        }
    }
}

impl Paw {
    /// Lets apps hand over pictures drawn by the GPU, as the renderer can
    /// take them.
    fn offer_buffers(&mut self, renderer: &mut GlesRenderer) {
        use smithay::backend::renderer::ImportMemWl;
        self.protocols.shm.update_formats(renderer.shm_formats());
        let formats: FormatSet = renderer.dmabuf_formats();
        if formats.iter().next().is_none() {
            log::info!("no GPU buffers from apps: the renderer takes none");
            return;
        }
        let device = EGLDevice::device_for_display(renderer.egl_context().display());
        let node = device.and_then(|d| d.try_get_render_node()).ok().flatten();
        let feedback = node.and_then(|node| {
            DmabufFeedbackBuilder::new(node.dev_id(), formats.clone())
                .build()
                .ok()
        });
        self.gpu_buffers = node.map(|node| {
            use smithay::backend::allocator::Fourcc;
            let drawn = renderer.egl_context().dmabuf_render_formats();
            let plain = drawn.iter().filter(|f| f.code == Fourcc::Xrgb8888);
            (node.dev_id(), plain.map(|f| f.modifier.into()).collect())
        });
        let state = &mut self.protocols.dmabuf;
        match feedback {
            Some(it) => state.create_global_with_default_feedback::<Paw>(&self.dh, &it),
            None => state.create_global::<Paw>(&self.dh, formats),
        };
    }
}

fn plain(size: Size<i32, Physical>) -> (PhysicalProperties, Mode) {
    let physical = PhysicalProperties {
        size: (0, 0).into(),
        subpixel: Subpixel::Unknown,
        make: "PawShell".into(),
        model: "Virtual".into(),
    };
    let mode = Mode {
        size,
        refresh: 60_000,
    };
    (physical, mode)
}
