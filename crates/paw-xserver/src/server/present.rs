//! Present: what Mesa's Vulkan and EGL drivers ask of every X server.
//! Software rendering (the usual case over SSH) only selects input and
//! queries capabilities, then sends frames with PutImage; PresentPixmap
//! copies the pixmap and reports it done at once.

use std::sync::Arc;

use x11rb_protocol::protocol::present as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{BAD_WINDOW, Ctx, GENERIC_EVENT, In, Op, PRESENT, sized};

/// SelectInput masks.
const COMPLETE_NOTIFY_MASK: u32 = 2;
const IDLE_NOTIFY_MASK: u32 = 4;

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // QueryVersion: 1.2.
        0 => {
            let reply = wire::QueryVersionReply {
                sequence: 0,
                length: 0,
                major_version: 1,
                minor_version: 2,
            };
            Some(sized(seq, reply.serialize()))
        }
        // Pixmap: copied now; idle and complete at once.
        1 => {
            let (window, pixmap, serial) = (r.u32(), r.u32(), r.u32());
            let (_valid, _update) = (r.u32(), r.u32());
            let (x, y) = (r.i16() as i32, r.i16() as i32);
            let (_crtc, _wait_fence, idle_fence) = (r.u32(), r.u32(), r.u32());
            let source = {
                let state = ctx.shared.state();
                if !state.windows.contains_key(&window) {
                    return ctx.error(BAD_WINDOW, window, PRESENT, minor);
                }
                state
                    .pixmaps
                    .get(&pixmap)
                    .map(|p| (p.ops.clone(), p.w as u32, p.h as u32))
            };
            if let Some((ops, w, h)) = source {
                ctx.draw(
                    window,
                    vec![Op::Copy {
                        background: None,
                        ops: Arc::clone(&ops),
                        from: (0, 0),
                        to: (x, y),
                        size: (w, h),
                    }],
                );
            }
            let mut state = ctx.shared.state();
            if let Some((_, t)) = state.fences.get_mut(&idle_fence) {
                *t = true;
            }
            let (ust, msc) = clock(ctx);
            for (&eid, &(w, client, mask)) in &state.present {
                if w != window {
                    continue;
                }
                if mask & IDLE_NOTIFY_MASK != 0 {
                    let e = wire::IdleNotifyEvent {
                        response_type: GENERIC_EVENT,
                        extension: PRESENT,
                        sequence: 0,
                        length: 0,
                        event_type: wire::IDLE_NOTIFY_EVENT,
                        event: eid,
                        window,
                        serial,
                        pixmap,
                        idle_fence,
                    };
                    ctx.out.push((client, sized(0, e.serialize())));
                }
                if mask & COMPLETE_NOTIFY_MASK != 0 {
                    let e = complete(eid, window, serial, wire::CompleteKind::PIXMAP, ust, msc);
                    ctx.out.push((client, e));
                }
            }
            None
        }
        // NotifyMSC: reached now.
        2 => {
            let (window, serial) = (r.u32(), r.u32());
            let state = ctx.shared.state();
            let (ust, msc) = clock(ctx);
            for (&eid, &(w, client, mask)) in &state.present {
                if w == window && mask & COMPLETE_NOTIFY_MASK != 0 {
                    let e = complete(
                        eid,
                        window,
                        serial,
                        wire::CompleteKind::NOTIFY_MSC,
                        ust,
                        msc,
                    );
                    ctx.out.push((client, e));
                }
            }
            None
        }
        // SelectInput
        3 => {
            let (eid, window, mask) = (r.u32(), r.u32(), r.u32());
            let mut state = ctx.shared.state();
            if !state.windows.contains_key(&window) {
                return ctx.error(BAD_WINDOW, window, PRESENT, minor);
            }
            if mask == 0 {
                state.present.remove(&eid);
            } else {
                state.present.insert(eid, (window, ctx.client, mask));
            }
            None
        }
        // QueryCapabilities: none (no async flips, no fences).
        4 => {
            let reply = wire::QueryCapabilitiesReply {
                sequence: 0,
                length: 0,
                capabilities: 0,
            };
            Some(sized(seq, reply.serialize()))
        }
        _ => None,
    }
}

/// Microseconds and a 60 Hz frame count, from the server's start.
fn clock(ctx: &Ctx) -> (u64, u64) {
    let us = ctx.shared.started.elapsed().as_micros() as u64;
    (us, us / 16_667)
}

fn complete(
    eid: u32,
    window: u32,
    serial: u32,
    kind: wire::CompleteKind,
    ust: u64,
    msc: u64,
) -> Vec<u8> {
    let e = wire::CompleteNotifyEvent {
        response_type: GENERIC_EVENT,
        extension: PRESENT,
        sequence: 0,
        length: 0,
        event_type: wire::COMPLETE_NOTIFY_EVENT,
        kind,
        mode: wire::CompleteMode::COPY,
        event: eid,
        window,
        serial,
        ust,
        msc,
    };
    sized(0, e.serialize())
}
