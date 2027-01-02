//! Swipes of several fingers on the touchpad, as XInput 2.4 has them:
//! GestureSwipeBegin, Update and End. The platform tells of swipes
//! anywhere on the screen: they go to the client that grabbed them, else
//! to the one that selected them on the window under the pointer or the
//! nearest above it, the root the last.
//!
//! What the platform's own settings give swipes is a property of the root
//! (`_PAW_TOUCHPAD_SWIPES`): a client that acts on them can do the same, or
//! say that both would act. Without it nobody has said anything.

use std::collections::HashMap;

use paw_core::gestures::{Doer, Swipe};
use x11rb_protocol::protocol::xinput as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::xinput::{self, MASTER_POINTER};
use super::{
    BAD_ACCESS, BAD_VALUE, BAD_WINDOW, Ctx, GENERIC_EVENT, In, Out, Outbox, Property, ROOT, Shared,
    State, XINPUT, child_below, desktops, local, reply, sized,
};

const BEGIN: u16 = wire::GESTURE_SWIPE_BEGIN_EVENT;
const UPDATE: u16 = wire::GESTURE_SWIPE_UPDATE_EVENT;
const END: u16 = wire::GESTURE_SWIPE_END_EVENT;

/// Entries ended by a zero: the fingers, the direction, who does it
/// (`overview` and `desktop`: left to clients; `-`: the platform) and what
/// it is called ("3 up overview Task View").
pub(super) const ASSIGNED: &str = "_PAW_TOUCHPAD_SWIPES";

/// A passive grab (XIPassiveGrabDevice) of swipes, of however many fingers.
struct Grab {
    window: u32,
    client: u32,
    mask: u64,
}

#[derive(Default)]
pub(super) struct Swipes {
    grabs: Vec<Grab>,
    /// Who was told of the beginning of the one going on, and is told the
    /// rest: window, client, event mask.
    going: Vec<(u32, u32, u64)>,
}

impl Swipes {
    pub(super) fn forget(&mut self, client: u32) {
        self.grabs.retain(|g| g.client != client);
        self.going.retain(|(_, c, _)| *c != client);
    }
}

/// Whether a client may select these events on a window, which has others'
/// selections: all three or none, and one client only (XI 2.4).
pub(super) fn check(
    others: &HashMap<u32, HashMap<u16, u64>>,
    client: u32,
    mask: u64,
) -> Result<(), u8> {
    const ALL: u64 = 1 << BEGIN | 1 << UPDATE | 1 << END;
    if mask & ALL == 0 {
        return Ok(());
    }
    if mask & ALL != ALL {
        return Err(BAD_VALUE);
    }
    let taken = |(c, m): (&u32, &HashMap<u16, u64>)| *c != client && xinput::union(m) & ALL != 0;
    if others.iter().any(taken) {
        return Err(BAD_ACCESS);
    }
    Ok(())
}

/// XIPassiveGrabDevice. Only swipes can be grabbed: other grabs are
/// answered as granted.
pub(super) fn grab(ctx: &mut Ctx, r: &mut In) -> Option<Vec<u8>> {
    let _time = r.u32();
    let window = r.u32();
    let _cursor = r.u32();
    let detail = r.u32();
    let _device = r.u16();
    let (modifiers, words) = (r.u16(), r.u16());
    let kind = r.u8();
    // The modes, and owner events: a grabbed swipe has one receiver.
    r.skip(3 + 2);
    let mask = xinput::event_mask(r, words);
    let mut refused = Vec::new();
    if kind == u8::from(wire::GrabType::GESTURE_SWIPE_BEGIN) {
        if detail != 0 {
            return ctx.error(BAD_VALUE, detail, XINPUT, 54);
        }
        let mut state = ctx.shared.state();
        if window != ROOT && !state.windows.contains_key(&window) {
            drop(state);
            return ctx.error(BAD_WINDOW, window, XINPUT, 54);
        }
        let grabs = &mut state.swipes.grabs;
        if (grabs.iter()).any(|g| g.window == window && g.client != ctx.client) {
            refused = (0..modifiers).map(|_| r.u32()).collect();
        } else {
            grabs.retain(|g| g.window != window);
            grabs.push(Grab {
                window,
                client: ctx.client,
                mask,
            });
        }
    }
    let mut b = Out::default();
    b.u16(refused.len() as u16).zeros(22);
    for modifiers in refused {
        const ALREADY_GRABBED: u8 = 1;
        b.u32(modifiers).u8(ALREADY_GRABBED).zeros(3);
    }
    Some(reply(ctx.seq, 0, b.0))
}

/// XIPassiveUngrabDevice
pub(super) fn ungrab(ctx: &mut Ctx, r: &mut In) -> Option<Vec<u8>> {
    let window = r.u32();
    r.skip(4 + 4);
    if r.u8() == u8::from(wire::GrabType::GESTURE_SWIPE_BEGIN) {
        let mut state = ctx.shared.state();
        let grabs = &mut state.swipes.grabs;
        grabs.retain(|g| (g.window, g.client) != (window, ctx.client));
    }
    None
}

/// The client windows under the pointer, outermost first.
fn under_pointer(state: &State) -> Vec<u32> {
    let mut path = Vec::new();
    let mut next = state.hovered;
    while let Some(id) = next.filter(|id| *id != ROOT && path.len() < 64) {
        path.push(id);
        next = state.windows.get(&id).map(|w| w.parent);
    }
    path.reverse();
    path
}

/// Who gets a swipe that begins: window, client and event mask.
fn receivers(state: &State, path: &[u32]) -> Vec<(u32, u32, u64)> {
    let grabbed = std::iter::once(&ROOT)
        .chain(path)
        .find_map(|&window| state.swipes.grabs.iter().find(|g| g.window == window));
    if let Some(g) = grabbed {
        return vec![(g.window, g.client, g.mask)];
    }
    let windows = path.iter().rev().filter_map(|id| {
        let window = state.windows.get(id)?;
        Some((*id, &window.xi_masks))
    });
    windows
        .chain([(ROOT, &state.root_xi)])
        .map(|(window, masks)| {
            let masks = masks.iter().map(|(client, m)| (*client, xinput::union(m)));
            masks
                .filter(|(_, mask)| mask & (1 << BEGIN) != 0)
                .map(|(client, mask)| (window, client, mask))
                .collect::<Vec<_>>()
        })
        .find(|who| !who.is_empty())
        .unwrap_or_default()
}

/// The platform tells of a swipe.
pub(super) fn swiped(shared: &Shared, swipe: Swipe) {
    let (event, fingers, delta, cancelled) = match swipe {
        Swipe::Begin { fingers } => (BEGIN, fingers, (0., 0.), false),
        Swipe::Update { fingers, dx, dy } => (UPDATE, fingers, (dx, dy), false),
        Swipe::End { fingers, cancelled } => (END, fingers, (0., 0.), cancelled),
    };
    let (px, py) = shared.native.pointer();
    let screen = shared.native.screen();
    let root = (px - screen.x, py - screen.y);
    let mut out = Outbox::new();
    {
        let mut state = shared.state();
        let path = under_pointer(&state);
        if event == BEGIN {
            state.swipes.going = receivers(&state, &path);
        }
        for &(window, client, mask) in &state.swipes.going {
            if mask & (1 << event) == 0 {
                continue;
            }
            let (at, child) = if window == ROOT {
                (root, path.first().copied().unwrap_or(0))
            } else {
                (local(&state, window, root), child_below(&path, window))
            };
            let fixed = |v: f64| (v * 65536.).round() as i32;
            let flags = if cancelled {
                wire::GestureSwipeEventFlags::GESTURE_SWIPE_CANCELLED
            } else {
                0u32.into()
            };
            let e = wire::GestureSwipeBeginEvent {
                response_type: GENERIC_EVENT,
                extension: XINPUT,
                sequence: 0,
                length: 0,
                event_type: event,
                deviceid: MASTER_POINTER,
                time: shared.time(),
                detail: fingers,
                root: ROOT,
                event: window,
                child,
                root_x: root.0 << 16,
                root_y: root.1 << 16,
                event_x: at.0 << 16,
                event_y: at.1 << 16,
                delta_x: fixed(delta.0),
                delta_y: fixed(delta.1),
                delta_unaccel_x: fixed(delta.0),
                delta_unaccel_y: fixed(delta.1),
                sourceid: MASTER_POINTER,
                mods: xinput::mods(state.mods),
                group: xinput::group(state.group),
                flags,
            };
            out.push((client, sized(0, e.serialize())));
        }
        if event == END {
            state.swipes.going.clear();
        }
    }
    shared.send(out);
}

/// What the platform gives swipes may be something else now.
pub(super) fn changed(shared: &Shared) {
    let mut out = Outbox::new();
    desktops::notify(shared, &mut shared.state(), ASSIGNED, &mut out);
    shared.send(out);
}

pub(super) fn root_atom(shared: &Shared) -> Option<&'static str> {
    shared.native.assigned_swipes().map(|_| ASSIGNED)
}

pub(super) fn assigned(shared: &Shared) -> Option<Property> {
    let mut text = String::new();
    for it in shared.native.assigned_swipes()? {
        let by = match it.by {
            Doer::Platform => "-",
            Doer::Overview => "overview",
            Doer::Desktop => "desktop",
        };
        let (fingers, direction) = (it.fingers, it.direction.name());
        text += &format!("{fingers} {direction} {by} {}\0", it.label);
    }
    let utf8 = shared.state().atoms.intern("UTF8_STRING");
    Some((utf8, 8, text.into_bytes()))
}
