//! Present: what Mesa's Vulkan and EGL drivers ask of every X server.
//! Software rendering (the usual case over SSH) only selects input and
//! queries capabilities, then sends frames with PutImage; PresentPixmap
//! copies the pixmap at once. Both it and NotifyMSC are reported done when
//! the host draws the window's next frame, so a client that waits for that
//! draws as often as the display shows: a window's MSC counts the frames
//! waited for so.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use x11rb_protocol::protocol::present as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{
    BAD_WINDOW, Ctx, GENERIC_EVENT, HostEvent, In, Op, Outbox, PRESENT, Shared, State, sized,
};

/// PresentOptionAsync: does not wait for a frame.
const ASYNC: u32 = 1;
/// The host draws no frames of a window that is hidden: then after this
/// long.
const HIDDEN: Duration = Duration::from_millis(100);

/// Frames clients wait for.
#[derive(Default)]
pub(super) struct Frames {
    /// Frames counted, by top-level.
    counts: HashMap<u32, u64>,
    waits: Vec<Wait>,
}

struct Wait {
    top: u32,
    window: u32,
    serial: u32,
    kind: wire::CompleteKind,
    /// The frame waited for.
    target: u64,
    since: Instant,
}

/// The frame a request names, as Xorg reads it.
fn target(now: u64, wanted: u64, divisor: u64, remainder: u64, at_once: bool) -> u64 {
    if wanted > now {
        wanted
    } else if divisor == 0 {
        now + u64::from(!at_once)
    } else {
        let at = now - now % divisor + remainder;
        if at > now { at } else { at + divisor }
    }
}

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
            let options = r.u32();
            r.skip(4);
            let (wanted, divisor, remainder) = (u64_of(&mut r), u64_of(&mut r), u64_of(&mut r));
            let source = {
                let state = ctx.shared.state();
                if !state.windows.contains_key(&window) {
                    return ctx.error(BAD_WINDOW, window, PRESENT, minor);
                }
                state.pixmaps.get(&pixmap).map(|p| {
                    // As CopyArea: without alpha it has every pixel, so the
                    // frames before it are hidden, and let go.
                    let background = (!matches!(p.depth, 8 | 32)).then_some(0xff00_0000);
                    (background, p.ops.clone(), p.w as u32, p.h as u32)
                })
            };
            if let Some((background, ops, w, h)) = source {
                ctx.draw(
                    window,
                    vec![Op::Copy {
                        background,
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
            }
            drop(state);
            let frame = (wanted, divisor, remainder, options & ASYNC != 0);
            wait(ctx, window, serial, wire::CompleteKind::PIXMAP, frame);
            None
        }
        // NotifyMSC
        2 => {
            let (window, serial) = (r.u32(), r.u32());
            r.skip(4);
            let (wanted, divisor, remainder) = (u64_of(&mut r), u64_of(&mut r), u64_of(&mut r));
            if !ctx.shared.state().windows.contains_key(&window) {
                return ctx.error(BAD_WINDOW, window, PRESENT, minor);
            }
            let frame = (wanted, divisor, remainder, divisor == 0);
            wait(ctx, window, serial, wire::CompleteKind::NOTIFY_MSC, frame);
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

fn u64_of(r: &mut In) -> u64 {
    let low = r.u32() as u64;
    low | (r.u32() as u64) << 32
}

/// Tells of a frame when it comes, or now if it has: `frame` is the one
/// wanted, divisor and remainder, and whether now will do.
fn wait(
    ctx: &mut Ctx,
    window: u32,
    serial: u32,
    kind: wire::CompleteKind,
    (wanted, divisor, remainder, at_once): (u64, u64, u64, bool),
) {
    let shared = ctx.shared;
    let mut state = shared.state();
    let top = state.toplevel(window).unwrap_or(window);
    let now = state.frames.counts.get(&top).copied().unwrap_or(0);
    let wait = Wait {
        top,
        window,
        serial,
        kind,
        target: target(now, wanted, divisor, remainder, at_once),
        since: Instant::now(),
    };
    if wait.target <= now {
        tell(shared, &state, &wait, now, &mut ctx.out);
        return;
    }
    let asked = state.frames.waits.iter().any(|w| w.top == top);
    state.frames.waits.push(wait);
    drop(state);
    if !asked {
        shared.host(HostEvent::Frame(top));
    }
}

/// CompleteNotify to those who selected it.
fn tell(shared: &Shared, state: &State, wait: &Wait, msc: u64, out: &mut Outbox) {
    let ust = shared.started.elapsed().as_micros() as u64;
    for (&eid, &(window, client, mask)) in &state.present {
        if window == wait.window && mask & COMPLETE_NOTIFY_MASK != 0 {
            let e = complete(eid, window, wait.serial, wait.kind, ust, msc);
            out.push((client, e));
        }
    }
}

/// The host draws a frame of a top-level.
pub(super) fn frame(shared: &Shared, top: u32) {
    let mut out = Outbox::new();
    let more = {
        let mut state = shared.state();
        let count = state.frames.counts.entry(top).or_insert(0);
        *count += 1;
        let now = *count;
        let waits = std::mem::take(&mut state.frames.waits);
        let (due, later): (Vec<_>, Vec<_>) = waits
            .into_iter()
            .partition(|w| w.top == top && w.target <= now);
        for wait in &due {
            tell(shared, &state, wait, now, &mut out);
        }
        state.frames.waits = later;
        state.frames.waits.iter().any(|w| w.top == top)
    };
    shared.send(out);
    if more {
        shared.host(HostEvent::Frame(top));
    }
}

/// Frames of hidden windows, which the host does not draw. Called a few
/// dozen times a second.
pub(super) fn hidden(shared: &Shared) {
    let late: HashSet<u32> = {
        let mut state = shared.state();
        let mut late = HashSet::new();
        for wait in &mut state.frames.waits {
            if wait.since.elapsed() >= HIDDEN {
                wait.since = Instant::now();
                late.insert(wait.top);
            }
        }
        late
    };
    for top in late {
        frame(shared, top);
    }
}

/// Forgets windows that are gone.
pub(super) fn forget_dead(state: &mut State) {
    let State {
        frames, windows, ..
    } = state;
    frames.counts.retain(|top, _| windows.contains_key(top));
    frames.waits.retain(|w| windows.contains_key(&w.window));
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

#[cfg(test)]
mod tests {
    use super::target;

    #[test]
    fn frames_named() {
        // The next one; at once; a later one; every second one.
        assert_eq!(target(7, 0, 0, 0, false), 8);
        assert_eq!(target(7, 0, 0, 0, true), 7);
        assert_eq!(target(7, 9, 0, 0, false), 9);
        assert_eq!(target(7, 0, 1, 0, false), 8);
        assert_eq!(target(7, 0, 2, 1, false), 9);
    }
}
