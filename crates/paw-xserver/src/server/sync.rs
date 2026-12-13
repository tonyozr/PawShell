//! SYNC: counters and fences kept as values. GPUI makes a counter for
//! _NET_WM_SYNC_REQUEST and sets it after each frame; nothing waits here.

use x11rb_protocol::protocol::sync as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{BAD_IMPLEMENTATION, Ctx, In, SYNC, sized};

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    let int64 = |r: &mut In| {
        let hi = r.u32() as i32;
        let lo = r.u32();
        ((hi as i64) << 32) | lo as i64
    };
    match minor {
        // Initialize: 3.1.
        0 => {
            let reply = wire::InitializeReply {
                sequence: 0,
                length: 0,
                major_version: 3,
                minor_version: 1,
            };
            Some(sized(seq, reply.serialize()))
        }
        // ListSystemCounters: none.
        1 => {
            let reply = wire::ListSystemCountersReply {
                sequence: 0,
                length: 0,
                counters: Vec::new(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // CreateCounter
        2 => {
            let id = r.u32();
            let value = int64(&mut r);
            ctx.shared.state().counters.insert(id, (ctx.client, value));
            None
        }
        // SetCounter, ChangeCounter
        3 | 4 => {
            let id = r.u32();
            let value = int64(&mut r);
            if let Some((_, v)) = ctx.shared.state().counters.get_mut(&id) {
                *v = if minor == 3 {
                    value
                } else {
                    v.wrapping_add(value)
                };
            }
            None
        }
        // QueryCounter
        5 => {
            let id = r.u32();
            let value = ctx.shared.state().counters.get(&id).map_or(0, |c| c.1);
            let reply = wire::QueryCounterReply {
                sequence: 0,
                length: 0,
                counter_value: wire::Int64 {
                    hi: (value >> 32) as i32,
                    lo: value as u32,
                },
            };
            Some(sized(seq, reply.serialize()))
        }
        // DestroyCounter
        6 => {
            let id = r.u32();
            ctx.shared.state().counters.remove(&id);
            None
        }
        // GetPriority
        13 => {
            let reply = wire::GetPriorityReply {
                sequence: 0,
                length: 0,
                priority: 0,
            };
            Some(sized(seq, reply.serialize()))
        }
        // CreateFence
        14 => {
            let (_drawable, id) = (r.u32(), r.u32());
            let triggered = r.u8() != 0;
            ctx.shared
                .state()
                .fences
                .insert(id, (ctx.client, triggered));
            None
        }
        // TriggerFence, ResetFence
        15 | 16 => {
            let id = r.u32();
            if let Some((_, t)) = ctx.shared.state().fences.get_mut(&id) {
                *t = minor == 15;
            }
            None
        }
        // DestroyFence
        17 => {
            let id = r.u32();
            ctx.shared.state().fences.remove(&id);
            None
        }
        // QueryFence
        18 => {
            let id = r.u32();
            let triggered = ctx.shared.state().fences.get(&id).is_none_or(|f| f.1);
            let reply = wire::QueryFenceReply {
                sequence: 0,
                length: 0,
                triggered,
            };
            Some(sized(seq, reply.serialize()))
        }
        // QueryAlarm: alarms are not kept.
        10 => ctx.error(BAD_IMPLEMENTATION, 0, SYNC, minor),
        // Await, AwaitFence (nothing is pending), alarms, SetPriority.
        _ => None,
    }
}
