//! XInput 2: pointer events as GPUI (and GTK 3, Qt 5+) take them, keys and
//! the focus as GTK does. One master pointer and one master keyboard;
//! events go to the first window up from the pointer's (the focus, for
//! keys) where a client selected them, like core events. Swipes on the
//! touchpad (2.4) are in `gestures`.

use x11rb_protocol::protocol::xinput as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{
    BAD_IMPLEMENTATION, ClientWindow, Ctx, In, ModState, Out, ROOT, State, XINPUT, gestures, reply,
    sized,
};

pub(super) const MASTER_POINTER: u16 = 2;
pub(super) const MASTER_KEYBOARD: u16 = 3;

pub(super) const KEY_PRESS: u16 = 2;
pub(super) const KEY_RELEASE: u16 = 3;
pub(super) const BUTTON_PRESS: u16 = 4;
pub(super) const BUTTON_RELEASE: u16 = 5;
pub(super) const MOTION: u16 = 6;
pub(super) const ENTER: u16 = 7;
pub(super) const LEAVE: u16 = 8;
pub(super) const FOCUS_IN: u16 = 9;
pub(super) const FOCUS_OUT: u16 = 10;

/// XI 1 requests with replies: not offered.
const XI1_WITH_REPLY: &[u8] = &[
    2, 3, 5, 7, 9, 10, 11, 12, 13, 20, 22, 24, 26, 27, 28, 29, 30, 32, 34, 35, 36, 39,
];

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // GetExtensionVersion (XI 1): 2.4, present.
        1 => {
            let mut b = Out::default();
            b.u16(2).u16(4).u8(1);
            Some(reply(seq, 1, b.0))
        }
        // XIQueryPointer: where the pointer is, for a window.
        40 => {
            let window = r.u32();
            let shared = ctx.shared;
            let (px, py) = shared.native.pointer();
            let screen = shared.native.screen();
            let (rx, ry) = (px - screen.x, py - screen.y);
            let (ox, oy) = super::origin(shared, window).unwrap_or((0, 0));
            let held = shared.native.buttons();
            let state = shared.state();
            let reply = wire::XIQueryPointerReply {
                sequence: 0,
                length: 0,
                root: ROOT,
                child: 0,
                root_x: rx << 16,
                root_y: ry << 16,
                win_x: (rx - ox) << 16,
                win_y: (ry - oy) << 16,
                same_screen: true,
                mods: mods(state.mods),
                group: group(state.group),
                buttons: vec![buttons(state.buttons | held)],
            };
            Some(sized(seq, reply.serialize()))
        }
        // XIGetClientPointer
        45 => {
            let reply = wire::XIGetClientPointerReply {
                sequence: 0,
                length: 0,
                set: true,
                deviceid: MASTER_POINTER,
            };
            Some(sized(seq, reply.serialize()))
        }
        // XISelectEvents: the masks for all devices together.
        46 => {
            let window = r.u32();
            let count = r.u16();
            r.skip(2);
            // Each device's mask replaces only that device's: GPUI selects
            // pointer events for all master devices, then hierarchy
            // changes for all devices.
            let mut masks = Vec::new();
            for _ in 0..count {
                let (device, len) = (r.u16(), r.u16());
                masks.push((device, event_mask(&mut r, len)));
            }
            log::debug!(
                "XISelectEvents client {} window {window:#x}: {masks:x?}",
                ctx.client
            );
            let mut state = ctx.shared.state();
            let others = match state.windows.get(&window) {
                Some(w) => &w.xi_masks,
                None => &state.root_xi,
            };
            let wanted = masks.iter().map(|(_, mask)| *mask);
            if let Err(code) =
                { wanted }.try_for_each(|mask| gestures::check(others, ctx.client, mask))
            {
                drop(state);
                return ctx.error(code, window, XINPUT, minor);
            }
            if let Some(w) = state.windows.get_mut(&window) {
                let selected = w.xi_masks.entry(ctx.client).or_default();
                for (device, mask) in masks {
                    if mask == 0 {
                        selected.remove(&device);
                    } else {
                        selected.insert(device, mask);
                    }
                }
                if selected.is_empty() {
                    w.xi_masks.remove(&ctx.client);
                }
            } else if window == ROOT {
                // The root: raw motion (xeyes), see `Shared::poll_pointer`,
                // and swipes.
                let selected = state.root_xi.entry(ctx.client).or_default();
                for (device, mask) in masks {
                    if mask == 0 {
                        selected.remove(&device);
                    } else {
                        selected.insert(device, mask);
                    }
                }
                if selected.is_empty() {
                    state.root_xi.remove(&ctx.client);
                }
            } else {
                return ctx.error(super::BAD_WINDOW, window, XINPUT, minor);
            }
            None
        }
        // XIQueryVersion: 2.4 (with swipes).
        47 => {
            let (major, minor) = (r.u16(), r.u16());
            let (major, minor) = if (major, minor) < (2, 4) {
                (major, minor)
            } else {
                (2, 4)
            };
            let reply = wire::XIQueryVersionReply {
                sequence: 0,
                length: 0,
                major_version: major,
                minor_version: minor,
            };
            Some(sized(seq, reply.serialize()))
        }
        // XIQueryDevice: the two master devices.
        48 => {
            let wanted = r.u16();
            // How clients know that there are swipes.
            let gestures = wire::DeviceClass {
                len: 2,
                sourceid: MASTER_POINTER,
                data: wire::DeviceClassData::Gesture(wire::DeviceClassDataGesture {
                    num_touches: 5,
                }),
            };
            let gestures = (ctx.shared.native.has_touchpad()).then_some(gestures);
            let device = |id: u16, type_, attachment, name: &[u8]| wire::XIDeviceInfo {
                deviceid: id,
                type_,
                attachment,
                enabled: true,
                name: name.to_vec(),
                classes: (gestures.iter())
                    .filter(|_| id == MASTER_POINTER)
                    .cloned()
                    .collect(),
            };
            let infos = [
                device(
                    MASTER_POINTER,
                    wire::DeviceType::MASTER_POINTER,
                    MASTER_KEYBOARD,
                    b"Virtual core pointer",
                ),
                device(
                    MASTER_KEYBOARD,
                    wire::DeviceType::MASTER_KEYBOARD,
                    MASTER_POINTER,
                    b"Virtual core keyboard",
                ),
            ]
            .into_iter()
            .filter(|d| wanted <= 1 || d.deviceid == wanted)
            .collect();
            let reply = wire::XIQueryDeviceReply {
                sequence: 0,
                length: 0,
                infos,
            };
            Some(sized(seq, reply.serialize()))
        }
        // XIGetFocus
        50 => {
            let focus = ctx.shared.state().focus.unwrap_or(0);
            let mut b = Out::default();
            b.u32(focus);
            Some(reply(seq, 0, b.0))
        }
        // XIGrabDevice: granted (core grabs carry the pointer here).
        // XIGrabDevice: the pointer's events go to the window (as its mask
        // says); the keyboard's keys.
        51 => {
            let window = r.u32();
            let (_time, _cursor) = (r.u32(), r.u32());
            let device = r.u16();
            let (_mode, _paired_mode) = (r.u8(), r.u8());
            let owner_events = r.u8() != 0;
            r.skip(1);
            let len = r.u16();
            let mask = event_mask(&mut r, len);
            let mut state = ctx.shared.state();
            if !state.viewable(window) {
                // GrabNotViewable
                let mut b = Out::default();
                b.u8(3);
                return Some(reply(seq, 0, b.0));
            }
            if device != MASTER_KEYBOARD {
                state.xi_device_grab = Some((window, ctx.client, mask, owner_events));
                state.xi_grab = None;
            }
            if device == MASTER_KEYBOARD || device <= 1 {
                state.keyboard_grab = Some((window, ctx.client));
                state.xi_key_grab = Some((mask, owner_events));
            }
            let mut b = Out::default();
            b.u8(0);
            Some(reply(seq, 0, b.0))
        }
        // XIUngrabDevice
        52 => {
            let (_time, device) = (r.u32(), r.u16());
            let mut state = ctx.shared.state();
            if device != MASTER_KEYBOARD
                && state
                    .xi_device_grab
                    .is_some_and(|(_, c, ..)| c == ctx.client)
            {
                state.xi_device_grab = None;
            }
            if (device == MASTER_KEYBOARD || device <= 1)
                && state.keyboard_grab.is_some_and(|(_, c)| c == ctx.client)
            {
                state.keyboard_grab = None;
            }
            None
        }
        54 => gestures::grab(ctx, &mut r),
        55 => gestures::ungrab(ctx, &mut r),
        // XIListProperties: none.
        56 => Some(reply(seq, 0, vec![0; 24])),
        // XIGetProperty: no such property.
        59 => Some(reply(seq, 0, vec![0; 24])),
        // XIGetSelectedEvents: the client's mask on the window.
        60 => {
            let window = r.u32();
            let mut masks: Vec<(u16, u64)> = {
                let state = ctx.shared.state();
                let all = match state.windows.get(&window) {
                    Some(w) => Some(&w.xi_masks),
                    None => (window == ROOT).then_some(&state.root_xi),
                };
                all.and_then(|all| all.get(&ctx.client))
                    .map(|m| m.iter().map(|(&d, &m)| (d, m)).collect())
                    .unwrap_or_default()
            };
            masks.sort();
            let mut b = Out::default();
            b.u16(masks.len() as u16).zeros(22);
            for (device, mask) in masks {
                b.u16(device)
                    .u16(2)
                    .u32(mask as u32)
                    .u32((mask >> 32) as u32);
            }
            Some(reply(seq, 0, b.0))
        }
        m if XI1_WITH_REPLY.contains(&m) => ctx.error(BAD_IMPLEMENTATION, 0, XINPUT, minor),
        _ => None,
    }
}

/// A mask of events, in `words` words: the events there are fit in two.
pub(super) fn event_mask(r: &mut In, words: u16) -> u64 {
    (0..words).fold(0, |mask, i| {
        let word = u64::from(r.u32());
        if i < 2 { mask | word << (32 * i) } else { mask }
    })
}

pub(super) fn mods(mods: ModState) -> wire::ModifierInfo {
    let m = (mods & 0xff) as u32;
    wire::ModifierInfo {
        base: m,
        latched: 0,
        locked: 0,
        effective: m,
    }
}

pub(super) fn group(group: u8) -> wire::GroupInfo {
    wire::GroupInfo {
        base: 0,
        latched: 0,
        locked: group,
        effective: group,
    }
}

/// Core button bits (Button1 0x100...) as XI 2's (bit n: button n).
fn buttons(state: ModState) -> u32 {
    ((state >> 8) as u32 & 0x1f) << 1
}

/// The first window up the path (root first) where a client selected
/// `event`: that window and client.
pub(super) fn target(state: &State, path: &[u32], event: u16) -> Option<(u32, u32)> {
    path.iter().rev().find_map(|&id| {
        let w = state.windows.get(&id)?;
        w.xi_masks
            .iter()
            .find(|(_, m)| union(m) & (1 << event) != 0)
            .map(|(&client, _)| (id, client))
    })
}

/// What a client selected on a window, for our only (master) devices:
/// all its masks apply.
pub(super) fn union(masks: &std::collections::HashMap<u16, u64>) -> u64 {
    masks.values().fold(0, |a, m| a | m)
}

const RAW_MOTION: u16 = 17;

/// The clients that selected raw motion on the root.
pub(super) fn raw_listeners(state: &State) -> Vec<u32> {
    state
        .root_xi
        .iter()
        .filter(|(_, m)| union(m) & (1 << RAW_MOTION) != 0)
        .map(|(&c, _)| c)
        .collect()
}

/// RawMotion of the master pointer: x and y moved by `delta`.
pub(super) fn raw_motion(time: u32, delta: (i32, i32)) -> Vec<u8> {
    let fp = |v: i32| wire::Fp3232 {
        integral: v,
        frac: 0,
    };
    let e = wire::RawMotionEvent {
        response_type: super::GENERIC_EVENT,
        extension: XINPUT,
        sequence: 0,
        length: 0,
        event_type: RAW_MOTION,
        deviceid: MASTER_POINTER,
        time,
        detail: 0,
        sourceid: MASTER_POINTER,
        flags: 0u32.into(),
        valuator_mask: vec![0b11],
        axisvalues: vec![fp(delta.0), fp(delta.1)],
        axisvalues_raw: vec![fp(delta.0), fp(delta.1)],
    };
    sized(0, e.serialize())
}

/// Whether `client` selected `event` on `window`.
pub(super) fn selected(state: &State, window: u32, client: u32, event: u16) -> bool {
    state
        .windows
        .get(&window)
        .and_then(|w| w.xi_masks.get(&client))
        .is_some_and(|m| union(m) & (1 << event) != 0)
}

/// The clients that selected `event` on `window` itself.
pub(super) fn listeners(state: &State, window: u32, event: u16) -> Vec<u32> {
    state.windows.get(&window).map_or(Vec::new(), |w| {
        w.xi_masks
            .iter()
            .filter(|(_, m)| union(m) & (1 << event) != 0)
            .map(|(&c, _)| c)
            .collect()
    })
}

/// Where and how an event happened.
pub(super) struct At {
    pub time: u32,
    pub root: (i32, i32),
    pub local: (i32, i32),
    pub mods: ModState,
    pub buttons: ModState,
    pub group: u8,
}

/// ButtonPress, ButtonRelease or Motion. The pointer's x and y go as
/// valuators 0 and 1 (GPUI moves only when they are there).
pub(super) fn device_event(event: u16, detail: u32, window: u32, child: u32, at: &At) -> Vec<u8> {
    let e = wire::ButtonPressEvent {
        response_type: super::GENERIC_EVENT,
        extension: XINPUT,
        sequence: 0,
        length: 0,
        event_type: event,
        deviceid: MASTER_POINTER,
        time: at.time,
        detail,
        root: ROOT,
        event: window,
        child,
        root_x: at.root.0 << 16,
        root_y: at.root.1 << 16,
        event_x: at.local.0 << 16,
        event_y: at.local.1 << 16,
        sourceid: MASTER_POINTER,
        flags: 0u32.into(),
        mods: mods(at.mods),
        group: group(at.group),
        button_mask: vec![buttons(at.buttons)],
        valuator_mask: vec![0b11],
        axisvalues: vec![
            wire::Fp3232 {
                integral: at.root.0,
                frac: 0,
            },
            wire::Fp3232 {
                integral: at.root.1,
                frac: 0,
            },
        ],
    };
    sized(0, e.serialize())
}

/// The clients that selected `event`, one of the keyboard's, on a window
/// (for all devices, the master ones, or the master keyboard).
pub(super) fn keyboard_clients(w: &ClientWindow, event: u16) -> impl Iterator<Item = u32> {
    w.xi_masks
        .iter()
        .filter(move |(_, masks)| {
            [0, 1, MASTER_KEYBOARD]
                .iter()
                .any(|d| masks.get(d).is_some_and(|m| m & (1 << event) != 0))
        })
        .map(|(&client, _)| client)
}

/// KeyPress or KeyRelease.
pub(super) fn key_event(event: u16, keycode: u8, window: u32, child: u32, at: &At) -> Vec<u8> {
    let e = wire::KeyPressEvent {
        response_type: super::GENERIC_EVENT,
        extension: XINPUT,
        sequence: 0,
        length: 0,
        event_type: event,
        deviceid: MASTER_KEYBOARD,
        time: at.time,
        detail: keycode as u32,
        root: ROOT,
        event: window,
        child,
        root_x: at.root.0 << 16,
        root_y: at.root.1 << 16,
        event_x: at.local.0 << 16,
        event_y: at.local.1 << 16,
        sourceid: MASTER_KEYBOARD,
        flags: 0u32.into(),
        mods: mods(at.mods),
        group: group(at.group),
        button_mask: vec![buttons(at.buttons)],
        valuator_mask: Vec::new(),
        axisvalues: Vec::new(),
    };
    sized(0, e.serialize())
}

/// FocusIn or FocusOut.
pub(super) fn focus_event(event: u16, window: u32, at: &At) -> Vec<u8> {
    let e = wire::FocusInEvent {
        response_type: super::GENERIC_EVENT,
        extension: XINPUT,
        sequence: 0,
        length: 0,
        event_type: event,
        deviceid: MASTER_KEYBOARD,
        time: at.time,
        sourceid: MASTER_KEYBOARD,
        mode: wire::NotifyMode::NORMAL,
        detail: wire::NotifyDetail::NONLINEAR,
        root: ROOT,
        event: window,
        child: 0,
        root_x: at.root.0 << 16,
        root_y: at.root.1 << 16,
        event_x: at.local.0 << 16,
        event_y: at.local.1 << 16,
        same_screen: true,
        focus: true,
        mods: mods(at.mods),
        group: group(at.group),
        buttons: vec![buttons(at.buttons)],
    };
    sized(0, e.serialize())
}

/// Enter or Leave.
/// `focus`: the window is the focus window or inside it.
pub(super) fn crossing_event(event: u16, window: u32, focus: bool, at: &At) -> Vec<u8> {
    let e = wire::EnterEvent {
        response_type: super::GENERIC_EVENT,
        extension: XINPUT,
        sequence: 0,
        length: 0,
        event_type: event,
        deviceid: MASTER_POINTER,
        time: at.time,
        sourceid: MASTER_POINTER,
        mode: wire::NotifyMode::NORMAL,
        detail: wire::NotifyDetail::ANCESTOR,
        root: ROOT,
        event: window,
        child: 0,
        root_x: at.root.0 << 16,
        root_y: at.root.1 << 16,
        event_x: at.local.0 << 16,
        event_y: at.local.1 << 16,
        same_screen: true,
        focus,
        mods: mods(at.mods),
        group: group(at.group),
        buttons: vec![buttons(at.buttons)],
    };
    sized(0, e.serialize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use x11rb_protocol::x11_utils::TryParse;

    #[test]
    fn events_parse() {
        let at = At {
            time: 7,
            root: (300, 200),
            local: (20, 10),
            mods: 0x4,
            buttons: 0x100,
            group: 1,
        };
        let bytes = device_event(MOTION, 0, 0x20_0001, 0, &at);
        assert_eq!(bytes[0], 35);
        assert_eq!(
            bytes.len(),
            32 + 4 * u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize
        );
        let (e, rest) = wire::ButtonPressEvent::try_parse(&bytes).expect("parses");
        assert!(rest.is_empty());
        assert_eq!(e.event_type, MOTION);
        assert_eq!((e.event_x >> 16, e.event_y >> 16), (20, 10));
        assert_eq!(e.valuator_mask, vec![3]);
        assert_eq!(e.button_mask, vec![0b10]);
        let bytes = crossing_event(LEAVE, 0x20_0001, true, &at);
        let (e, rest) = wire::EnterEvent::try_parse(&bytes).expect("parses");
        assert!(rest.is_empty());
        assert_eq!(e.buttons, vec![0b10]);
    }
}
