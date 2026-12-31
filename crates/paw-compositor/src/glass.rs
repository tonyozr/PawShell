//! Live glass: what is under a panel, blurred, drawn below it.
//!
//! A pane is an element of its own right under its panel. When something
//! beneath it changed, it is damaged as a whole: all of that is drawn anew
//! there, in order, and the pane, coming last, copies it from the
//! framebuffer and blurs it (dual Kawase: halved some times, then doubled).
//! Until the next change it draws what it has, whatever goes on above it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::CStr;
use std::rc::Rc;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, ffi,
};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Frame, Offscreen, Texture as _};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::utils::{Buffer, Physical, Rectangle, Scale, Size, Transform};

/// How often the picture is halved: how far it blurs.
const HALVINGS: usize = 4;
/// How far apart the samples are, in logical pixels.
const REACH: f32 = 1.4;

const VERTEX: &CStr = c"#version 100
attribute vec2 at;
varying vec2 uv;
uniform float flip;
void main() {
    uv = vec2(at.x, mix(at.y, 1.0 - at.y, flip));
    gl_Position = vec4(at * 2.0 - 1.0, 0.0, 1.0);
}
";

const DOWN: &CStr = c"#version 100
precision highp float;
varying vec2 uv;
uniform sampler2D tex;
uniform vec2 step;
void main() {
    vec3 sum = texture2D(tex, uv).rgb * 4.0;
    sum += texture2D(tex, uv - step).rgb;
    sum += texture2D(tex, uv + step).rgb;
    sum += texture2D(tex, uv + vec2(step.x, -step.y)).rgb;
    sum += texture2D(tex, uv - vec2(step.x, -step.y)).rgb;
    gl_FragColor = vec4(sum / 8.0, 1.0);
}
";

const UP: &CStr = c"#version 100
precision highp float;
varying vec2 uv;
uniform sampler2D tex;
uniform vec2 step;
void main() {
    vec3 sum = texture2D(tex, uv + vec2(-step.x * 2.0, 0.0)).rgb;
    sum += texture2D(tex, uv + vec2(-step.x, step.y)).rgb * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, step.y * 2.0)).rgb;
    sum += texture2D(tex, uv + step).rgb * 2.0;
    sum += texture2D(tex, uv + vec2(step.x * 2.0, 0.0)).rgb;
    sum += texture2D(tex, uv + vec2(step.x, -step.y)).rgb * 2.0;
    sum += texture2D(tex, uv + vec2(0.0, -step.y * 2.0)).rgb;
    sum += texture2D(tex, uv - step).rgb * 2.0;
    gl_FragColor = vec4(sum / 12.0, 1.0);
}
";

/// A pass's program and where its parameters are.
#[derive(Clone, Copy, Debug)]
struct Pass {
    program: u32,
    at: u32,
    tex: i32,
    step: i32,
    flip: i32,
}

#[derive(Clone, Copy, Debug)]
struct Tools {
    down: Pass,
    up: Pass,
    framebuffer: u32,
    /// What is copied from the screen.
    copy: u32,
}

/// What was beneath a pane when it was last drawn.
pub type Beneath = Vec<(Id, CommitCounter, Rectangle<i32, Physical>)>;

/// The pane of a panel in a view.
#[derive(Debug)]
struct Pane {
    id: Id,
    commit: Cell<CommitCounter>,
    /// To be copied and blurred anew.
    stale: Cell<bool>,
    beneath: RefCell<Beneath>,
    /// The picture halved once, twice and so on.
    levels: Vec<GlesTexture>,
    size: Size<i32, Physical>,
}

#[derive(Default)]
pub struct Glass {
    /// None inside: the GPU cannot.
    tools: Option<Option<Tools>>,
    /// Drawing failed: no more of it.
    failed: Rc<Cell<bool>>,
    panes: HashMap<(ObjectId, (i32, i32)), Rc<Pane>>,
}

/// Where a pane is in the view, and how it is cut.
pub struct Cut {
    /// All of it, also what is off the screen.
    pub whole: Rectangle<i32, Physical>,
    pub radius: f32,
    pub opacity: f32,
    pub program: GlesTexProgram,
}

pub struct GlassElement {
    pane: Rc<Pane>,
    tools: Tools,
    failed: Rc<Cell<bool>>,
    /// The part on the screen.
    place: Rectangle<i32, Physical>,
    cut: Cut,
    reach: f32,
    /// The view's height.
    height: i32,
}

impl Glass {
    /// Whether panes can be had, as far as is known.
    pub fn works(&self) -> bool {
        !self.failed.get() && !matches!(self.tools, Some(None))
    }

    /// The pane under a panel, in the view that begins at `view` and is so
    /// large. `kept`: the same one is drawn in the frames to come.
    pub fn pane(
        &mut self,
        renderer: &mut GlesRenderer,
        key: (ObjectId, (i32, i32)),
        kept: bool,
        cut: Cut,
        size: Size<i32, Physical>,
        scale: f64,
    ) -> Option<GlassElement> {
        let place = cut.whole.intersection(Rectangle::from_size(size))?;
        if self.failed.get() || place.size.w < 2 || place.size.h < 2 {
            return None;
        }
        let tools = (*self.tools.get_or_insert_with(|| {
            tools(renderer)
                .inspect_err(|err| log::warn!("no glass under panels: {err}"))
                .ok()
        }))?;
        let known = self
            .panes
            .get(&key)
            .filter(|p| kept && p.size == place.size);
        let pane = match known {
            Some(pane) => pane.clone(),
            None => {
                // The element stays the same one when it is resized.
                let old = self.panes.get(&key).filter(|_| kept);
                let (id, mut commit) = old.map_or_else(
                    || (Id::new(), CommitCounter::default()),
                    |old| (old.id.clone(), old.commit.get()),
                );
                commit.increment();
                let pane = Rc::new(Pane {
                    id,
                    commit: Cell::new(commit),
                    stale: Cell::new(true),
                    beneath: RefCell::default(),
                    levels: levels(renderer, place.size)
                        .inspect_err(|err| log::warn!("a pane of glass: {err}"))
                        .ok()?,
                    size: place.size,
                });
                if kept {
                    // Those of panels gone meanwhile.
                    if self.panes.len() > 60 {
                        self.panes.clear();
                    }
                    self.panes.insert(key, pane.clone());
                }
                pane
            }
        };
        Some(GlassElement {
            pane,
            tools,
            failed: self.failed.clone(),
            place,
            cut,
            reach: REACH * scale as f32,
            height: size.h,
        })
    }
}

fn levels(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
) -> Result<Vec<GlesTexture>, GlesError> {
    let sizes = (1..=HALVINGS).map(|n| ((size.w >> n).max(1), (size.h >> n).max(1)));
    sizes
        .map(|size| renderer.create_buffer(Fourcc::Abgr8888, size.into()))
        .collect()
}

fn tools(renderer: &mut GlesRenderer) -> anyhow::Result<Tools> {
    renderer.with_context(|gl| {
        // SAFETY: the renderer's context is current; all names are ours.
        unsafe {
            let (down, up) = (pass(gl, DOWN)?, pass(gl, UP)?);
            let (mut framebuffer, mut copy) = (0, 0);
            gl.GenFramebuffers(1, &mut framebuffer);
            gl.GenTextures(1, &mut copy);
            Ok(Tools {
                down,
                up,
                framebuffer,
                copy,
            })
        }
    })?
}

/// SAFETY: a current context.
unsafe fn pass(gl: &ffi::Gles2, fragment: &CStr) -> anyhow::Result<Pass> {
    unsafe {
        let compile = |kind, source: &CStr| {
            let shader = gl.CreateShader(kind);
            gl.ShaderSource(shader, 1, &source.as_ptr(), std::ptr::null());
            gl.CompileShader(shader);
            shader
        };
        let shaders = [
            compile(ffi::VERTEX_SHADER, VERTEX),
            compile(ffi::FRAGMENT_SHADER, fragment),
        ];
        let program = gl.CreateProgram();
        for shader in shaders {
            gl.AttachShader(program, shader);
        }
        gl.LinkProgram(program);
        for shader in shaders {
            gl.DeleteShader(shader);
        }
        let mut linked = 0;
        gl.GetProgramiv(program, ffi::LINK_STATUS, &mut linked);
        anyhow::ensure!(linked != 0, "a blur shader does not compile");
        let uniform = |name: &CStr| gl.GetUniformLocation(program, name.as_ptr());
        Ok(Pass {
            program,
            at: gl.GetAttribLocation(program, c"at".as_ptr()) as u32,
            tex: uniform(c"tex"),
            step: uniform(c"step"),
            flip: uniform(c"flip"),
        })
    }
}

impl GlassElement {
    /// Tells it what is beneath: another than before, and it is damaged.
    pub fn lies_on(&self, beneath: Beneath) {
        if *self.pane.beneath.borrow() != beneath {
            self.pane.beneath.replace(beneath);
            self.pane.stale.set(true);
            let mut commit = self.pane.commit.get();
            commit.increment();
            self.pane.commit.set(commit);
        }
    }

    /// Copies the screen below and blurs it.
    fn blur(&self, gl: &ffi::Gles2, upturned: bool) -> bool {
        let place = self.place;
        let size = |level: usize| {
            let size = self.pane.levels[level].size();
            (size.w, size.h)
        };
        let id = |level: usize| self.pane.levels[level].tex_id();
        // SAFETY: the context is current; what is changed is put back as
        // it was, but for what the renderer sets for each of its draws.
        unsafe {
            while gl.GetError() != ffi::NO_ERROR {}
            let mut screen = 0;
            let mut viewport = [0; 4];
            gl.GetIntegerv(ffi::FRAMEBUFFER_BINDING, &mut screen);
            gl.GetIntegerv(ffi::VIEWPORT, viewport.as_mut_ptr());
            let scissor = gl.IsEnabled(ffi::SCISSOR_TEST) == ffi::TRUE;
            gl.Disable(ffi::SCISSOR_TEST);
            gl.Disable(ffi::BLEND);
            gl.ActiveTexture(ffi::TEXTURE0);

            let smooth = |texture| {
                gl.BindTexture(ffi::TEXTURE_2D, texture);
                for (key, value) in [
                    (ffi::TEXTURE_MIN_FILTER, ffi::LINEAR),
                    (ffi::TEXTURE_MAG_FILTER, ffi::LINEAR),
                    (ffi::TEXTURE_WRAP_S, ffi::CLAMP_TO_EDGE),
                    (ffi::TEXTURE_WRAP_T, ffi::CLAMP_TO_EDGE),
                ] {
                    gl.TexParameteri(ffi::TEXTURE_2D, key, value as i32);
                }
            };
            smooth(self.tools.copy);
            let y = if upturned {
                self.height - place.loc.y - place.size.h
            } else {
                place.loc.y
            };
            let (w, h) = (place.size.w, place.size.h);
            // Without alpha: the screen may have none to copy.
            gl.CopyTexImage2D(ffi::TEXTURE_2D, 0, ffi::RGB, place.loc.x, y, w, h, 0);

            gl.BindFramebuffer(ffi::FRAMEBUFFER, self.tools.framebuffer);
            gl.BindBuffer(ffi::ARRAY_BUFFER, 0);
            let square: [f32; 8] = [0., 0., 1., 0., 0., 1., 1., 1.];
            let draw = |pass: Pass, from: u32, of: (i32, i32), to: usize, flip: bool| {
                smooth(from);
                let (w, h) = size(to);
                gl.FramebufferTexture2D(
                    ffi::FRAMEBUFFER,
                    ffi::COLOR_ATTACHMENT0,
                    ffi::TEXTURE_2D,
                    id(to),
                    0,
                );
                gl.Viewport(0, 0, w, h);
                gl.UseProgram(pass.program);
                gl.Uniform1i(pass.tex, 0);
                let step = |n: i32| 0.5 * self.reach / n as f32;
                gl.Uniform2f(pass.step, step(of.0), step(of.1));
                gl.Uniform1f(pass.flip, f32::from(u8::from(flip)));
                gl.EnableVertexAttribArray(pass.at);
                let corners = square.as_ptr().cast();
                gl.VertexAttribPointer(pass.at, 2, ffi::FLOAT, ffi::FALSE, 0, corners);
                // The renderer may have left one there.
                if gl.VertexAttribDivisor.is_loaded() {
                    gl.VertexAttribDivisor(pass.at, 0);
                }
                gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
                gl.DisableVertexAttribArray(pass.at);
            };
            draw(self.tools.down, self.tools.copy, (w, h), 0, upturned);
            for level in 1..HALVINGS {
                draw(
                    self.tools.down,
                    id(level - 1),
                    size(level - 1),
                    level,
                    false,
                );
            }
            for level in (1..HALVINGS).rev() {
                draw(self.tools.up, id(level), size(level), level - 1, false);
            }

            gl.BindTexture(ffi::TEXTURE_2D, 0);
            gl.BindFramebuffer(ffi::FRAMEBUFFER, screen as u32);
            gl.Viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.Enable(ffi::BLEND);
            if scissor {
                gl.Enable(ffi::SCISSOR_TEST);
            }
            gl.GetError() == ffi::NO_ERROR
        }
    }
}

impl Element for GlassElement {
    fn id(&self) -> &Id {
        &self.pane.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.pane.commit.get()
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        let size = self.pane.levels[0].size();
        Rectangle::from_size(size.to_f64())
    }
    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.place
    }
    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for GlassElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let upturned = match frame.transformation() {
            Transform::Normal => false,
            Transform::Flipped180 => true,
            // Turned some other way: the panel without glass.
            _ => return Ok(()),
        };
        if self.failed.get() {
            return Ok(());
        }
        if self.pane.stale.get() {
            if !frame.with_context(|gl| self.blur(gl, upturned))? {
                log::warn!("no glass under panels: the GPU cannot copy the screen");
                self.failed.set(true);
                return Ok(());
            }
            self.pane.stale.set(false);
        }
        let whole = self.cut.whole;
        let (at, size) = (whole.loc.to_f64(), whole.size.to_f64());
        let of = (at.x as f32, at.y as f32, size.w as f32, size.h as f32);
        let height = if upturned { self.height as f32 } else { 0. };
        frame.render_texture_from_to(
            &self.pane.levels[0],
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            self.cut.opacity,
            Some(&self.cut.program),
            &[
                Uniform::new("box", of),
                Uniform::new("radius", self.cut.radius),
                Uniform::new("upturned", height),
            ],
        )
    }
}
