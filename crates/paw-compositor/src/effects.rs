//! Rounded corners and shadows, for what does not draw its own: windows
//! with our title bar, the shell's menus and banners.

use std::collections::HashMap;

use crate::glass::Glass;
use smithay::backend::renderer::Frame;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::element::PixelShaderElement;
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Transform};

/// The corners' radius, logical.
pub const RADIUS: i32 = 10;
/// How far a shadow goes, and how much lower than its window it is.
const BLUR: i32 = 24;
const DROP: i32 = 8;
const DARK: f32 = 0.32;

const ROUND: &str = r#"#version 100
//_DEFINES_
#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif
precision highp float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif
uniform float alpha;
varying vec2 v_coords;
uniform vec4 box;
uniform float radius;
// The height to count from the bottom of, or 0.
uniform float upturned;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 color = texture2D(tex, v_coords);
#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif
    vec2 at = gl_FragCoord.xy;
    if (upturned > 0.0)
        at.y = upturned - at.y;
    vec2 q = abs(at - box.xy - box.zw * 0.5) - box.zw * 0.5 + radius;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    gl_FragColor = color * alpha * clamp(0.5 - d, 0.0, 1.0);
}
"#;

const SHADOW: &str = r#"
precision highp float;
uniform vec2 size;
uniform float alpha;
varying vec2 v_coords;
// In the element's logical pixels.
uniform vec2 area;
uniform float blur;
uniform float drop;
uniform float radius;
uniform float dark;

float box(vec2 at, vec2 middle, vec2 half_size, float r) {
    vec2 q = abs(at - middle) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
    vec2 at = v_coords * area;
    vec2 half_size = area * 0.5 - vec2(blur, blur + drop * 0.5);
    vec2 middle = vec2(area.x * 0.5, blur + half_size.y);
    float d = box(at, middle + vec2(0.0, drop), half_size, radius + blur * 0.5);
    float shade = 1.0 - smoothstep(-blur, blur, d);
    // None under the window itself: it may be see-through.
    float outside = clamp(box(at, middle, half_size, radius) * (size.x / area.x) + 0.5, 0.0, 1.0);
    gl_FragColor = vec4(0.0, 0.0, 0.0, shade * shade * dark * 2.0 * outside * alpha);
}
"#;

struct Programs {
    round: GlesTexProgram,
    shadow: GlesPixelProgram,
}

#[derive(Default)]
pub struct Effects {
    pub glass: Glass,
    /// None inside: the GPU cannot, all stays square.
    programs: Option<Option<Programs>>,
    /// By window, and by the view it is drawn in: an element kept is one
    /// not drawn again.
    shadows: HashMap<(ObjectId, (i32, i32)), PixelShaderElement>,
}

/// Where the corners are, in the output's pixels.
#[derive(Clone, Debug)]
pub struct Corners {
    program: GlesTexProgram,
    of: Rectangle<i32, Physical>,
    radius: f32,
    /// The output's height.
    height: i32,
}

impl Effects {
    fn programs(&mut self, renderer: &mut GlesRenderer) -> Option<&Programs> {
        let mut make = || -> Result<Programs, GlesError> {
            let one = |name| UniformName::new(name, UniformType::_1f);
            Ok(Programs {
                round: renderer.compile_custom_texture_shader(
                    ROUND,
                    &[
                        UniformName::new("box", UniformType::_4f),
                        one("radius"),
                        one("upturned"),
                    ],
                )?,
                shadow: renderer.compile_custom_pixel_shader(
                    SHADOW,
                    &[
                        UniformName::new("area", UniformType::_2f),
                        one("blur"),
                        one("drop"),
                        one("radius"),
                        one("dark"),
                    ],
                )?,
            })
        };
        self.programs
            .get_or_insert_with(|| {
                make()
                    .inspect_err(|err| log::warn!("no round corners nor shadows: {err}"))
                    .ok()
            })
            .as_ref()
    }

    pub fn corners(
        &mut self,
        renderer: &mut GlesRenderer,
        of: Rectangle<i32, Physical>,
        scale: f64,
        height: i32,
    ) -> Option<Corners> {
        Some(Corners {
            program: self.programs(renderer)?.round.clone(),
            of,
            radius: (f64::from(RADIUS) * scale) as f32,
            height,
        })
    }

    /// What cuts a texture to rounded corners.
    pub fn round(&mut self, renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
        Some(self.programs(renderer)?.round.clone())
    }

    /// The shadow of a window at `rect` of the view that begins at `view`.
    pub fn shadow(
        &mut self,
        renderer: &mut GlesRenderer,
        window: ObjectId,
        view: (i32, i32),
        rect: Rectangle<i32, Logical>,
    ) -> Option<PixelShaderElement> {
        let program = self.programs(renderer)?.shadow.clone();
        let area = Rectangle::new(
            rect.loc - Point::from((BLUR, BLUR)),
            (rect.size.w + 2 * BLUR, rect.size.h + 2 * BLUR + DROP).into(),
        );
        let uniforms = || {
            vec![
                Uniform::new("area", (area.size.w as f32, area.size.h as f32)),
                Uniform::new("blur", BLUR as f32),
                Uniform::new("drop", DROP as f32),
                Uniform::new("radius", RADIUS as f32),
                Uniform::new("dark", DARK),
            ]
        };
        // Those of windows gone meanwhile.
        if self.shadows.len() > 200 {
            self.shadows.clear();
        }
        let kind = Kind::Unspecified;
        let shadow = self
            .shadows
            .entry((window, view))
            .or_insert_with(|| PixelShaderElement::new(program, area, None, 1., uniforms(), kind));
        let sized = shadow.geometry(1.0.into()).size;
        if (sized.w, sized.h) != (area.size.w, area.size.h) {
            shadow.update_uniforms(uniforms());
        }
        shadow.resize(area, None);
        Some(shadow.clone())
    }
}

/// An element cut to rounded corners.
#[derive(Debug)]
pub struct Rounded<E> {
    pub inner: E,
    pub corners: Corners,
}

impl<E: Element> Element for Rounded<E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    /// Without the rows that have corners.
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        let (of, r) = (self.corners.of, self.corners.radius.ceil() as i32);
        let at = self.inner.geometry(scale).loc;
        let mut whole = of;
        whole.loc.y += r;
        whole.size.h = (of.size.h - 2 * r).max(0);
        whole.loc -= at;
        let regions = self.inner.opaque_regions(scale);
        regions
            .iter()
            .filter_map(|region| region.intersection(whole))
            .collect()
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<E: RenderElement<GlesRenderer>> RenderElement<GlesRenderer> for Rounded<E> {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), <GlesRenderer as smithay::backend::renderer::RendererSuper>::Error> {
        let Corners {
            program,
            of,
            radius,
            height,
        } = &self.corners;
        let upturned = match frame.transformation() {
            Transform::Normal => 0.,
            Transform::Flipped180 => *height as f32,
            // Turned some other way: square.
            _ => return self.inner.draw(frame, src, dst, damage, opaque_regions),
        };
        let (at, size) = (of.loc, of.size);
        let place = (at.x as f32, at.y as f32, size.w as f32, size.h as f32);
        frame.override_default_tex_program(
            program.clone(),
            vec![
                Uniform::new("box", place),
                Uniform::new("radius", *radius),
                Uniform::new("upturned", upturned),
            ],
        );
        let drawn = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        drawn
    }
}
