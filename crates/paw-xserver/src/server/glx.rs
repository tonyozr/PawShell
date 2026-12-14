//! GLX, for clients that render OpenGL themselves (Mesa's software
//! renderer, "drisw"): the server only describes its visuals as GL
//! configurations and keeps the clients' context ids; the client draws
//! with its own CPU and sends each frame with PutImage. There is no
//! server-side GL: indirect rendering (GLX Render) is dropped.
//!
//! Mesa matches these configurations with its driver's by colour, depth
//! and stencil sizes, double buffering and the like (not colour masks): an
//! application asking for a double-buffered RGB visual with depth finds
//! one.

use super::{BAD_IMPLEMENTATION, Ctx, GLX_ERROR, In, Out, VISUAL, VISUAL32, reply};

const VENDOR: &str = "PawShell";
const VERSION: &str = "1.4";
const EXTENSIONS: &str = "GLX_ARB_create_context GLX_ARB_create_context_profile \
                          GLX_ARB_multisample GLX_EXT_visual_info GLX_EXT_visual_rating \
                          GLX_SGIX_fbconfig GLX_SGIX_pbuffer";

// Attributes (glx.h).
const GLX_USE_GL: u32 = 1;
const GLX_BUFFER_SIZE: u32 = 2;
const GLX_LEVEL: u32 = 3;
const GLX_RGBA: u32 = 4;
const GLX_DOUBLEBUFFER: u32 = 5;
const GLX_STEREO: u32 = 6;
const GLX_AUX_BUFFERS: u32 = 7;
const GLX_RED_SIZE: u32 = 8;
const GLX_GREEN_SIZE: u32 = 9;
const GLX_BLUE_SIZE: u32 = 10;
const GLX_ALPHA_SIZE: u32 = 11;
const GLX_DEPTH_SIZE: u32 = 12;
const GLX_STENCIL_SIZE: u32 = 13;
const GLX_ACCUM_RED_SIZE: u32 = 14;
const GLX_ACCUM_GREEN_SIZE: u32 = 15;
const GLX_ACCUM_BLUE_SIZE: u32 = 16;
const GLX_ACCUM_ALPHA_SIZE: u32 = 17;
const GLX_CONFIG_CAVEAT: u32 = 0x20;
const GLX_X_VISUAL_TYPE: u32 = 0x22;
const GLX_TRANSPARENT_TYPE: u32 = 0x23;
const GLX_NONE: u32 = 0x8000;
const GLX_TRUE_COLOR: u32 = 0x8002;
const GLX_VISUAL_ID: u32 = 0x800B;
const GLX_SCREEN: u32 = 0x800C;
const GLX_DRAWABLE_TYPE: u32 = 0x8010;
const GLX_RENDER_TYPE: u32 = 0x8011;
const GLX_X_RENDERABLE: u32 = 0x8012;
const GLX_FBCONFIG_ID: u32 = 0x8013;
const GLX_MAX_PBUFFER_WIDTH: u32 = 0x8016;
const GLX_MAX_PBUFFER_HEIGHT: u32 = 0x8017;
const GLX_MAX_PBUFFER_PIXELS: u32 = 0x8018;
const GLX_SAMPLE_BUFFERS: u32 = 100_000;
const GLX_SAMPLES: u32 = 100_001;
const GLX_RGBA_BIT: u32 = 1;
/// Window, pixmap and pbuffer.
const DRAWABLES: u32 = 0x7;
/// X's TrueColor visual class.
const TRUE_COLOR: u32 = 4;
/// GLXBadContext.
const BAD_CONTEXT: u8 = 0;

/// One configuration: its visual, alpha, double buffering, depth and
/// stencil.
#[derive(Clone, Copy, Debug)]
struct Config {
    visual: u32,
    alpha: u32,
    double: bool,
    depth: u32,
    stencil: u32,
}

/// Each visual with and without double buffering, with the usual depth
/// and stencil buffers (what Mesa's software driver offers too).
fn configs() -> Vec<Config> {
    let mut out = Vec::new();
    for (visual, alpha) in [(VISUAL, 0), (VISUAL32, 8)] {
        for double in [true, false] {
            for (depth, stencil) in [(24, 8), (24, 0), (16, 0), (0, 0)] {
                out.push(Config {
                    visual,
                    alpha,
                    double,
                    depth,
                    stencil,
                });
            }
        }
    }
    out
}

fn fbconfig_id(i: usize) -> u32 {
    0x200 + i as u32
}

fn attributes(i: usize, c: &Config) -> Vec<(u32, u32)> {
    vec![
        (GLX_VISUAL_ID, c.visual),
        (GLX_FBCONFIG_ID, fbconfig_id(i)),
        (GLX_X_RENDERABLE, 1),
        (GLX_USE_GL, 1),
        (GLX_BUFFER_SIZE, 24 + c.alpha),
        (GLX_LEVEL, 0),
        (GLX_RGBA, 1),
        (GLX_DOUBLEBUFFER, c.double as u32),
        (GLX_STEREO, 0),
        (GLX_AUX_BUFFERS, 0),
        (GLX_RED_SIZE, 8),
        (GLX_GREEN_SIZE, 8),
        (GLX_BLUE_SIZE, 8),
        (GLX_ALPHA_SIZE, c.alpha),
        (GLX_DEPTH_SIZE, c.depth),
        (GLX_STENCIL_SIZE, c.stencil),
        (GLX_ACCUM_RED_SIZE, 0),
        (GLX_ACCUM_GREEN_SIZE, 0),
        (GLX_ACCUM_BLUE_SIZE, 0),
        (GLX_ACCUM_ALPHA_SIZE, 0),
        (GLX_RENDER_TYPE, GLX_RGBA_BIT),
        (GLX_DRAWABLE_TYPE, DRAWABLES),
        (GLX_X_VISUAL_TYPE, GLX_TRUE_COLOR),
        (GLX_CONFIG_CAVEAT, GLX_NONE),
        (GLX_TRANSPARENT_TYPE, GLX_NONE),
        (GLX_SAMPLE_BUFFERS, 0),
        (GLX_SAMPLES, 0),
        (GLX_SCREEN, 0),
        (GLX_MAX_PBUFFER_WIDTH, 8192),
        (GLX_MAX_PBUFFER_HEIGHT, 8192),
        (GLX_MAX_PBUFFER_PIXELS, 8192 * 8192),
    ]
}

/// A string reply (QueryServerString, QueryExtensionsString): its length
/// at byte 12, the string (with its NUL) after 32 bytes.
fn string_reply(seq: u16, text: &str) -> Vec<u8> {
    let mut b = Out::default();
    b.u32(0).u32(text.len() as u32 + 1).zeros(16);
    let mut body = b.0;
    body.extend(text.as_bytes());
    body.push(0);
    reply(seq, 0, body)
}

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // QueryVersion
        7 => {
            let mut b = Out::default();
            b.u32(1).u32(4);
            Some(reply(seq, 0, b.0))
        }
        // QueryExtensionsString
        18 => Some(string_reply(seq, EXTENSIONS)),
        // QueryServerString: vendor, version, extensions.
        19 => {
            let (_screen, name) = (r.u32(), r.u32());
            let text = match name {
                1 => VENDOR,
                2 => VERSION,
                _ => EXTENSIONS,
            };
            Some(string_reply(seq, text))
        }
        // ClientInfo, SetClientInfoARB, SetClientInfo2ARB; WaitGL, WaitX;
        // Render, RenderLarge (indirect GL: not drawn); SwapBuffers (the
        // client's own); VendorPrivate.
        20 | 33 | 35 | 8 | 9 | 1 | 2 | 11 | 16 => None,
        // GetVisualConfigs: the 18 values every visual has, then pairs.
        14 => {
            let configs = configs();
            let extra = [
                (GLX_CONFIG_CAVEAT, GLX_NONE),
                (GLX_TRANSPARENT_TYPE, GLX_NONE),
                (GLX_SAMPLE_BUFFERS, 0),
                (GLX_SAMPLES, 0),
            ];
            // The first of each visual: double-buffered, depth and stencil.
            let visuals: Vec<&Config> = [VISUAL, VISUAL32]
                .iter()
                .filter_map(|v| configs.iter().find(|c| c.visual == *v))
                .collect();
            let props = 18 + extra.len() * 2;
            let mut b = Out::default();
            b.u32(visuals.len() as u32).u32(props as u32).zeros(16);
            for c in visuals {
                for v in [
                    c.visual,
                    TRUE_COLOR,
                    1,
                    8,
                    8,
                    8,
                    c.alpha,
                    0,
                    0,
                    0,
                    0,
                    c.double as u32,
                    0,
                    24 + c.alpha,
                    c.depth,
                    c.stencil,
                    0,
                    0,
                ] {
                    b.u32(v);
                }
                for (a, v) in extra {
                    b.u32(a).u32(v);
                }
            }
            Some(reply(seq, 0, b.0))
        }
        // GetFBConfigs: attribute pairs for each.
        21 => {
            let configs = configs();
            let pairs = attributes(0, &configs[0]).len();
            let mut b = Out::default();
            b.u32(configs.len() as u32).u32(pairs as u32).zeros(16);
            for (i, c) in configs.iter().enumerate() {
                for (a, v) in attributes(i, c) {
                    b.u32(a).u32(v);
                }
            }
            Some(reply(seq, 0, b.0))
        }
        // CreateContext, CreateNewContext, CreateContextAttribsARB: the
        // context is the client's (it renders); its id is kept.
        3 | 24 | 34 => {
            let context = r.u32();
            ctx.shared.state().glx_contexts.insert(context, ctx.client);
            None
        }
        // DestroyContext
        4 => {
            let context = r.u32();
            ctx.shared.state().glx_contexts.remove(&context);
            None
        }
        // IsDirect: yes, the client renders.
        6 => {
            let context = r.u32();
            if !ctx.shared.state().glx_contexts.contains_key(&context) {
                return ctx.error(GLX_ERROR + BAD_CONTEXT, context, super::GLX, minor);
            }
            let mut b = Out::default();
            b.u8(1);
            Some(reply(seq, 0, b.0))
        }
        // MakeCurrent, MakeContextCurrent: a context tag.
        5 | 26 => {
            let mut b = Out::default();
            b.u32(1);
            Some(reply(seq, 0, b.0))
        }
        // QueryContext, GetDrawableAttributes: nothing more to say.
        25 | 29 => {
            let mut b = Out::default();
            b.u32(0);
            Some(reply(seq, 0, b.0))
        }
        // CreateGLXPixmap, DestroyGLXPixmap, CreatePixmap, DestroyPixmap,
        // CreatePbuffer, DestroyPbuffer, ChangeDrawableAttributes,
        // CreateWindow, DeleteWindow: the X drawables are what is drawn on.
        13 | 15 | 22 | 23 | 27 | 28 | 30 | 31 | 32 => None,
        _ => ctx.error(BAD_IMPLEMENTATION, 0, super::GLX, minor),
    }
}
