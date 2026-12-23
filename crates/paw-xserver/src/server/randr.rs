//! RandR 1.5, read-only: one output, the root's size, at 60 Hz; the
//! monitors in it are told as such (GetMonitors). GPUI
//! needs it: without screen resources it never starts a window's refresh
//! loop, and draws only its first frame. The monitor has no physical size,
//! so GPUI's scale stays 1 (as without RandR).

use x11rb_protocol::protocol::randr as wire;
use x11rb_protocol::protocol::render::SubPixel;
use x11rb_protocol::x11_utils::Serialize;

use super::{BAD_IMPLEMENTATION, Ctx, In, RANDR, clamp_u16, clamp16, sized};

/// Our only CRTC, output and mode.
const CRTC: u32 = 0x60;
const OUTPUT: u32 = 0x61;
const MODE: u32 = 0x62;
const OUTPUT_NAME: &[u8] = b"paw-0";
const HZ: u32 = 60;

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    let screen = ctx.shared.native.screen();
    let (w, h) = (
        screen.w.clamp(1, 32767) as u16,
        screen.h.clamp(1, 32767) as u16,
    );
    let time = ctx.shared.time();
    let mode = || wire::ModeInfo {
        id: MODE,
        width: w,
        height: h,
        // Refresh = dot clock / (htotal * vtotal).
        dot_clock: w as u32 * h as u32 * HZ,
        hsync_start: w,
        hsync_end: w,
        htotal: w,
        hskew: 0,
        vsync_start: h,
        vsync_end: h,
        vtotal: h,
        name_len: 0,
        mode_flags: 0u32.into(),
    };
    let resources = || wire::GetScreenResourcesCurrentReply {
        sequence: 0,
        length: 0,
        timestamp: time,
        config_timestamp: time,
        crtcs: vec![CRTC],
        outputs: vec![OUTPUT],
        modes: vec![mode()],
        names: Vec::new(),
    };
    match minor {
        // QueryVersion: up to 1.5.
        0 => {
            let (major, minor) = (r.u32(), r.u32());
            let (major, minor) = if (major, minor) < (1, 5) {
                (major, minor)
            } else {
                (1, 5)
            };
            let reply = wire::QueryVersionReply {
                sequence: 0,
                length: 0,
                major_version: major,
                minor_version: minor,
            };
            Some(sized(seq, reply.serialize()))
        }
        // SelectInput: nothing ever changes.
        4 => None,
        // GetScreenSizeRange: the size it has.
        6 => {
            let reply = wire::GetScreenSizeRangeReply {
                sequence: 0,
                length: 0,
                min_width: w,
                min_height: h,
                max_width: w,
                max_height: h,
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetScreenResources and GetScreenResourcesCurrent: the same
        // layout.
        8 | 25 => Some(sized(seq, resources().serialize())),
        // GetOutputInfo
        9 => {
            let reply = wire::GetOutputInfoReply {
                status: wire::SetConfig::SUCCESS,
                sequence: 0,
                length: 0,
                timestamp: time,
                crtc: CRTC,
                mm_width: 0,
                mm_height: 0,
                connection: wire::Connection::CONNECTED,
                subpixel_order: SubPixel::UNKNOWN,
                num_preferred: 1,
                crtcs: vec![CRTC],
                modes: vec![MODE],
                clones: Vec::new(),
                name: OUTPUT_NAME.to_vec(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetCrtcInfo
        20 => {
            let reply = wire::GetCrtcInfoReply {
                status: wire::SetConfig::SUCCESS,
                sequence: 0,
                length: 0,
                timestamp: time,
                x: 0,
                y: 0,
                width: w,
                height: h,
                mode: MODE,
                rotation: wire::Rotation::ROTATE0,
                rotations: wire::Rotation::ROTATE0,
                outputs: vec![OUTPUT],
                possible: vec![OUTPUT],
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetOutputPrimary
        31 => {
            let reply = wire::GetOutputPrimaryReply {
                sequence: 0,
                length: 0,
                output: OUTPUT,
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetMonitors
        42 => {
            let list = ctx.shared.native.monitors();
            let mut state = ctx.shared.state();
            let monitors = (list.iter().enumerate())
                .map(|(i, m)| wire::MonitorInfo {
                    name: state.atoms.intern(&format!("paw-{i}")),
                    primary: i == 0,
                    automatic: true,
                    x: clamp16(m.x - screen.x),
                    y: clamp16(m.y - screen.y),
                    width: clamp_u16(m.w),
                    height: clamp_u16(m.h),
                    width_in_millimeters: 0,
                    height_in_millimeters: 0,
                    // The one there is goes with the primary.
                    outputs: if i == 0 { vec![OUTPUT] } else { Vec::new() },
                })
                .collect();
            let reply = wire::GetMonitorsReply {
                sequence: 0,
                length: 0,
                timestamp: time,
                n_outputs: 1,
                monitors,
            };
            Some(sized(seq, reply.serialize()))
        }
        // The rest change the configuration, or ask what we do not keep.
        _ => {
            log::debug!("RandR request {minor}: not implemented");
            ctx.error(BAD_IMPLEMENTATION, 0, RANDR, minor)
        }
    }
}

#[cfg(test)]
mod tests {
    use x11rb_protocol::protocol::randr as wire;
    use x11rb_protocol::x11_utils::{Serialize, TryParse};

    #[test]
    fn refresh_rate() {
        // As GPUI computes it from the mode.
        let (w, h) = (5120u16, 1440u16);
        let mode = wire::ModeInfo {
            id: super::MODE,
            width: w,
            height: h,
            dot_clock: w as u32 * h as u32 * super::HZ,
            hsync_start: w,
            hsync_end: w,
            htotal: w,
            hskew: 0,
            vsync_start: h,
            vsync_end: h,
            vtotal: h,
            name_len: 0,
            mode_flags: 0u32.into(),
        };
        let hz = mode.dot_clock as f64 / (mode.htotal as f64 * mode.vtotal as f64);
        assert_eq!(hz, 60.0);
        let bytes = mode.serialize();
        let (back, rest) = wire::ModeInfo::try_parse(&bytes).unwrap();
        assert!(rest.is_empty());
        assert_eq!(back.dot_clock, mode.dot_clock);
    }
}
