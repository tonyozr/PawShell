//! XInput 2: pointer events as GPUI (and GTK 3, Qt 5+) take them. One
//! master pointer and one master keyboard; events go to the first window
//! up from the pointer's where a client selected them, like core events.

use x11rb_protocol::protocol::xinput as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{BAD_IMPLEMENTATION, Ctx, In, ModState, Out, ROOT, State, XINPUT, reply, sized};

pub(super) const MASTER_POINTER: u16 = 2;
pub(super) const MASTER_KEYBOARD: u16 = 3;

pub(super) const BUTTON_PRESS: u16 = 4;
pub(super) const BUTTON_RELEASE: u16 = 5;
pub(super) const MOTION: u16 = 6;
pub(super) const ENTER: u16 = 7;
pub(super) const LEAVE: u16 = 8;

/// XI 1 requests with replies: not offered.
const XI1_WITH_REPLY: &[u8] = &[
    2, 3, 5, 7, 9, 10, 11, 12, 13, 20, 22, 24, 26, 27, 28, 29, 30, 32, 34, 35, 36, 39,
];

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // GetExtensionVersion (XI 1): 2.2, present.
        1 => {
            let mut b = Out::default();
            b.u16(2).u16(2).u8(1);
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
                buttons: vec![buttons(state.buttons)],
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
            let mut mask = 0u32;
            let mut replace = false;
            for _ in 0..count {
                let (_device, len) = (r.u16(), r.u16());
                replace = true;
                for i in 0..len {
                    let m = r.u32();
                    if i == 0 {
                        mask |= m;
                    }
                }
            }
            let mut state = ctx.shared.state();
            if let Some(w) = state.windows.get_mut(&window) {
                if replace {
                    if mask == 0 {
                        w.xi_masks.remove(&ctx.client);
                    } else {
                        w.xi_masks.insert(ctx.client, mask);
                    }
                }
            } else if window != ROOT {
                return ctx.error(super::BAD_WINDOW, window, XINPUT, minor);
            }
            None
        }
        // XIQueryVersion: 2.2 (no gestures, no barriers).
        47 => {
            let (major, minor) = (r.u16(), r.u16());
            let (major, minor) = if (major, minor) < (2, 2) {
                (major, minor)
            } else {
                (2, 2)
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
            let device = |id: u16, type_, attachment, name: &[u8]| wire::XIDeviceInfo {
                deviceid: id,
                type_,
                attachment,
                enabled: true,
                name: name.to_vec(),
                classes: Vec::new(),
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
        51 => {
            let mut b = Out::default();
            b.u8(0);
            Some(reply(seq, 0, b.0))
        }
        // XIPassiveGrabDevice: no modifiers failed.
        54 => Some(reply(seq, 0, vec![0; 24])),
        // XIListProperties: none.
        56 => Some(reply(seq, 0, vec![0; 24])),
        // XIGetProperty: no such property.
        59 => Some(reply(seq, 0, vec![0; 24])),
        // XIGetSelectedEvents: the client's mask on the window.
        60 => {
            let window = r.u32();
            let mask = ctx
                .shared
                .state()
                .windows
                .get(&window)
                .and_then(|w| w.xi_masks.get(&ctx.client))
                .copied();
            let mut b = Out::default();
            match mask {
                Some(m) => {
                    b.u16(1).zeros(22).u16(MASTER_POINTER).u16(1).u32(m);
                }
                None => {
                    b.zeros(24);
                }
            }
            Some(reply(seq, 0, b.0))
        }
        m if XI1_WITH_REPLY.contains(&m) => ctx.error(BAD_IMPLEMENTATION, 0, XINPUT, minor),
        _ => None,
    }
}

fn mods(mods: ModState) -> wire::ModifierInfo {
    let m = (mods & 0xff) as u32;
    wire::ModifierInfo {
        base: m,
        latched: 0,
        locked: 0,
        effective: m,
    }
}

fn group(group: u8) -> wire::GroupInfo {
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
            .find(|(_, m)| *m & (1 << event) != 0)
            .map(|(&client, _)| (id, client))
    })
}

/// Whether `client` selected `event` on `window`.
pub(super) fn selected(state: &State, window: u32, client: u32, event: u16) -> bool {
    state
        .windows
        .get(&window)
        .and_then(|w| w.xi_masks.get(&client))
        .is_some_and(|m| m & (1 << event) != 0)
}

/// The clients that selected `event` on `window` itself.
pub(super) fn listeners(state: &State, window: u32, event: u16) -> Vec<u32> {
    state.windows.get(&window).map_or(Vec::new(), |w| {
        w.xi_masks
            .iter()
            .filter(|(_, m)| *m & (1 << event) != 0)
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

/// Enter or Leave.
pub(super) fn crossing_event(event: u16, window: u32, at: &At) -> Vec<u8> {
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
        focus: true,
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
        let bytes = crossing_event(LEAVE, 0x20_0001, &at);
        let (e, rest) = wire::EnterEvent::try_parse(&bytes).expect("parses");
        assert!(rest.is_empty());
        assert_eq!(e.buttons, vec![0b10]);
    }
}
