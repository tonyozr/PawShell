//! XKEYBOARD: the keyboard described whole, as libxkbcommon (GPUI, GTK,
//! Qt) and Xlib read it, and StateNotify when the modifiers or the group
//! change. The keymap is fixed (see `keymap`); nothing here changes it.

use x11rb_protocol::protocol::xkb as wire;
use x11rb_protocol::x11_utils::Serialize;

use super::{Ctx, In, ModState, Outbox, State, XKB_EVENT, sized};
use crate::keymap::{self, MAX_KEYCODE, MIN_KEYCODE};

/// The core keyboard's device id.
const DEVICE: u8 = 3;
/// SelectEvents: the event type bit of StateNotify.
pub(super) const STATE_NOTIFY: u16 = 1 << 2;
const KEYS: u8 = MAX_KEYCODE - MIN_KEYCODE + 1;

pub(super) fn request(ctx: &mut Ctx, minor: u8, body: &[u8]) -> Option<Vec<u8>> {
    let mut r = In { b: body, p: 0 };
    let seq = ctx.seq;
    match minor {
        // UseExtension: 1.0.
        0 => {
            let (major, _minor) = (r.u16(), r.u16());
            ctx.shared.state().xkb_events.entry(ctx.client).or_insert(0);
            let reply = wire::UseExtensionReply {
                supported: major == 1,
                sequence: 0,
                length: 0,
                server_major: 1,
                server_minor: 0,
            };
            Some(sized(seq, reply.serialize()))
        }
        // SelectEvents: StateNotify is the one sent.
        1 => {
            let _device = r.u16();
            let (affect, clear, all) = (r.u16(), r.u16(), r.u16());
            let (_affect_map, _map) = (r.u16(), r.u16());
            // Details follow for the types neither cleared nor all
            // selected, in bit order; NewKeyboardNotify's come first.
            let detailed = affect & !clear & !all;
            if detailed & 1 != 0 {
                r.skip(4);
            }
            let state_details = if detailed & STATE_NOTIFY != 0 {
                let (_affect, details) = (r.u16(), r.u16());
                details
            } else {
                0
            };
            let mut state = ctx.shared.state();
            let events = state.xkb_events.entry(ctx.client).or_insert(0);
            *events &= !(affect & clear);
            *events |= affect & all;
            if detailed & STATE_NOTIFY != 0 {
                if state_details != 0 {
                    *events |= STATE_NOTIFY;
                } else {
                    *events &= !STATE_NOTIFY;
                }
            }
            None
        }
        // GetState
        4 => {
            let state = ctx.shared.state();
            let (mods, group) = (state.mods as u8, state.group);
            let reply = wire::GetStateReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                mods: mods.into(),
                base_mods: mods.into(),
                latched_mods: 0u8.into(),
                locked_mods: 0u8.into(),
                group: group.into(),
                locked_group: group.into(),
                base_group: 0,
                latched_group: 0,
                compat_state: mods.into(),
                grab_mods: mods.into(),
                compat_grab_mods: mods.into(),
                lookup_mods: mods.into(),
                compat_lookup_mods: mods.into(),
                ptr_btn_state: state.buttons.into(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetControls: key repeat on (not for modifiers), two groups.
        6 => {
            let mut per_key_repeat = [0xff; 32];
            for key in keymap::keys().iter().filter(|k| k.modifier != 0) {
                per_key_repeat[key.code as usize / 8] &= !(1 << (key.code % 8));
            }
            let reply = wire::GetControlsReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                mouse_keys_dflt_btn: 1,
                num_groups: keymap::GROUP_NAMES.len() as u8,
                groups_wrap: 0,
                internal_mods_mask: 0u8.into(),
                ignore_lock_mods_mask: 0u8.into(),
                internal_mods_real_mods: 0u8.into(),
                ignore_lock_mods_real_mods: 0u8.into(),
                internal_mods_vmods: 0u16.into(),
                ignore_lock_mods_vmods: 0u16.into(),
                repeat_delay: 500,
                repeat_interval: 33,
                slow_keys_delay: 0,
                debounce_delay: 0,
                mouse_keys_delay: 0,
                mouse_keys_interval: 0,
                mouse_keys_time_to_max: 0,
                mouse_keys_max_speed: 0,
                mouse_keys_curve: 0,
                access_x_option: 0u16.into(),
                access_x_timeout: 0,
                access_x_timeout_options_mask: 0u16.into(),
                access_x_timeout_options_values: 0u16.into(),
                access_x_timeout_mask: 0u32.into(),
                access_x_timeout_values: 0u32.into(),
                enabled_controls: wire::BoolCtrl::REPEAT_KEYS,
                per_key_repeat,
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetMap
        8 => {
            let _device = r.u16();
            let (full, partial) = (r.u16(), r.u16());
            Some(sized(seq, map(full | partial).serialize()))
        }
        // GetCompatMap: no symbol interpretations, no group compat maps.
        10 => {
            let reply = wire::GetCompatMapReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                groups_rtrn: 0u8.into(),
                first_si_rtrn: 0,
                n_total_si: 0,
                si_rtrn: Vec::new(),
                group_rtrn: Vec::new(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetIndicatorState: no LEDs lit.
        12 => {
            let reply = wire::GetIndicatorStateReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                state: 0,
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetIndicatorMap: no LEDs.
        13 => {
            let reply = wire::GetIndicatorMapReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                which: 0,
                real_indicators: 0,
                n_indicators: 0,
                maps: Vec::new(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetNames
        17 => {
            let _device = r.u16();
            r.skip(2);
            let which = r.u32();
            let mut state = ctx.shared.state();
            Some(sized(seq, names(&mut state, which).serialize()))
        }
        // PerClientFlags: all supported, set as asked.
        21 => {
            let _device = r.u16();
            r.skip(2);
            let (change, value) = (r.u32(), r.u32());
            let reply = wire::PerClientFlagsReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                supported: 0x1fu32.into(),
                value: (change & value).into(),
                auto_ctrls: 0u32.into(),
                auto_ctrls_values: 0u32.into(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // GetDeviceInfo: the core keyboard, no LEDs or buttons.
        24 => {
            let reply = wire::GetDeviceInfoReply {
                device_id: DEVICE,
                sequence: 0,
                length: 0,
                present: 0u16.into(),
                supported: 0u16.into(),
                unsupported: 0u16.into(),
                first_btn_wanted: 0,
                n_btns_wanted: 0,
                first_btn_rtrn: 0,
                total_btns: 0,
                has_own_state: false,
                dflt_kbd_fb: 0,
                dflt_led_fb: 0,
                dev_type: 0,
                name: b"Paw keyboard".to_vec(),
                btn_actions: Vec::new(),
                leds: Vec::new(),
            };
            Some(sized(seq, reply.serialize()))
        }
        // The other requests with replies: not offered.
        15 | 20 | 22 | 23 | 101 => ctx.error(super::BAD_IMPLEMENTATION, 0, super::XKB, minor),
        // Bell, LatchLockState, SetControls, SetMap...: nothing to do.
        _ => None,
    }
}

/// The key types, in XKB's canonical order (`Kind` numbers them).
fn types() -> Vec<wire::KeyType> {
    let shift = keymap::SHIFT as u8;
    let entry = |mods: u8| wire::KTMapEntry {
        active: true,
        mods_mask: mods.into(),
        level: 1,
        mods_mods: mods.into(),
        mods_vmods: 0u16.into(),
    };
    let ty = |mask: u8, levels: u8, map: Vec<wire::KTMapEntry>| wire::KeyType {
        mods_mask: mask.into(),
        mods_mods: mask.into(),
        mods_vmods: 0u16.into(),
        num_levels: levels,
        has_preserve: false,
        map,
        preserve: Vec::new(),
    };
    let (lock, numlock) = (keymap::LOCK as u8, keymap::MOD2 as u8);
    vec![
        ty(0, 1, Vec::new()),
        ty(shift, 2, vec![entry(shift)]),
        ty(shift | lock, 2, vec![entry(shift), entry(lock)]),
        ty(shift | numlock, 2, vec![entry(shift), entry(numlock)]),
    ]
}

/// GetMap: every part asked for, over all keycodes.
fn map(parts: u16) -> wire::GetMapReply {
    let has = |part: wire::MapPart| parts & u16::from(part) != 0;
    let keys = keymap::keys();
    let sym_maps: Vec<wire::KeySymMap> = (MIN_KEYCODE..=MAX_KEYCODE)
        .map(|code| match keys.iter().find(|k| k.code == code) {
            Some(key) => {
                let width = key.groups.iter().map(|(_, s)| s.len()).max().unwrap_or(1);
                let mut kt_index = [0; 4];
                let mut syms = Vec::new();
                for (g, (kind, levels)) in key.groups.iter().enumerate() {
                    kt_index[g] = *kind as u8;
                    syms.extend(levels);
                    syms.extend(std::iter::repeat_n(0, width - levels.len()));
                }
                wire::KeySymMap {
                    kt_index,
                    group_info: key.groups.len() as u8,
                    width: width as u8,
                    syms,
                }
            }
            None => wire::KeySymMap {
                kt_index: [0; 4],
                group_info: 0,
                width: 1,
                syms: Vec::new(),
            },
        })
        .collect();
    let total_syms = sym_maps.iter().map(|m| m.syms.len() as u16).sum();
    let modmap: Vec<wire::KeyModMap> = keys
        .iter()
        .filter(|k| k.modifier != 0)
        .map(|k| wire::KeyModMap {
            keycode: k.code,
            mods: (k.modifier as u8).into(),
        })
        .collect();
    // Which keycodes a part covers, and how many entries it has.
    let span = |part, total: usize| {
        if has(part) {
            (MIN_KEYCODE, KEYS, total)
        } else {
            (0, 0, 0)
        }
    };
    let types = has(wire::MapPart::KEY_TYPES).then(types);
    let n_types = types.as_ref().map_or(0, |t| t.len() as u8);
    let (first_key_sym, n_key_syms, _) = span(wire::MapPart::KEY_SYMS, 0);
    let (first_key_action, n_key_actions, _) = span(wire::MapPart::KEY_ACTIONS, 0);
    let (first_key_behavior, n_key_behaviors, _) = span(wire::MapPart::KEY_BEHAVIORS, 0);
    let (first_key_explicit, n_key_explicit, _) = span(wire::MapPart::EXPLICIT_COMPONENTS, 0);
    let (first_mod_map_key, n_mod_map_keys, total_mod_map_keys) =
        span(wire::MapPart::MODIFIER_MAP, modmap.len());
    let (first_v_mod_map_key, n_v_mod_map_keys, _) = span(wire::MapPart::VIRTUAL_MOD_MAP, 0);
    wire::GetMapReply {
        device_id: DEVICE,
        sequence: 0,
        length: 0,
        min_key_code: MIN_KEYCODE,
        max_key_code: MAX_KEYCODE,
        first_type: 0,
        n_types,
        total_types: n_types,
        first_key_sym,
        total_syms: if has(wire::MapPart::KEY_SYMS) {
            total_syms
        } else {
            0
        },
        n_key_syms,
        first_key_action,
        // No actions: the server keeps the state (StateNotify).
        total_actions: 0,
        n_key_actions,
        first_key_behavior,
        n_key_behaviors,
        total_key_behaviors: 0,
        first_key_explicit,
        n_key_explicit,
        total_key_explicit: 0,
        first_mod_map_key,
        n_mod_map_keys,
        total_mod_map_keys: total_mod_map_keys as u8,
        first_v_mod_map_key,
        n_v_mod_map_keys,
        total_v_mod_map_keys: 0,
        virtual_mods: 0u16.into(),
        map: wire::GetMapMap {
            types_rtrn: types,
            syms_rtrn: has(wire::MapPart::KEY_SYMS).then_some(sym_maps),
            key_actions: has(wire::MapPart::KEY_ACTIONS).then(|| wire::GetMapMapKeyActions {
                acts_rtrn_count: vec![0; KEYS as usize],
                acts_rtrn_acts: Vec::new(),
            }),
            behaviors_rtrn: has(wire::MapPart::KEY_BEHAVIORS).then(Vec::new),
            vmods_rtrn: has(wire::MapPart::VIRTUAL_MODS).then(Vec::new),
            explicit_rtrn: has(wire::MapPart::EXPLICIT_COMPONENTS).then(Vec::new),
            modmap_rtrn: has(wire::MapPart::MODIFIER_MAP).then_some(modmap),
            vmodmap_rtrn: has(wire::MapPart::VIRTUAL_MOD_MAP).then(Vec::new),
        },
    }
}

/// GetNames: every name asked for.
fn names(state: &mut State, which: u32) -> wire::GetNamesReply {
    let has = |detail: wire::NameDetail| which & u32::from(detail) != 0;
    let mut atom = |name: &str| state.atoms.intern(name);
    let level_names: [&[&str]; 4] = [
        &["Any"],
        &["Base", "Shift"],
        &["Base", "Caps"],
        &["Base", "Number"],
    ];
    let type_names = ["ONE_LEVEL", "TWO_LEVEL", "ALPHABETIC", "KEYPAD"];
    let keys = keymap::keys();
    let key_names: Vec<wire::KeyName> = (MIN_KEYCODE..=MAX_KEYCODE)
        .map(|code| {
            let mut name = [0u8; 4];
            if let Some(key) = keys.iter().find(|k| k.code == code) {
                for (to, from) in name.iter_mut().zip(key.name.bytes()) {
                    *to = from;
                }
            }
            wire::KeyName { name }
        })
        .collect();
    let symbols = atom("pc+us+ru:2");
    let value_list = wire::GetNamesValueList {
        keycodes_name: has(wire::NameDetail::KEYCODES).then(|| atom("evdev")),
        geometry_name: has(wire::NameDetail::GEOMETRY).then(|| atom("pc(pc105)")),
        symbols_name: has(wire::NameDetail::SYMBOLS).then_some(symbols),
        phys_symbols_name: has(wire::NameDetail::PHYS_SYMBOLS).then_some(symbols),
        types_name: has(wire::NameDetail::TYPES).then(|| atom("complete")),
        compat_name: has(wire::NameDetail::COMPAT).then(|| atom("complete")),
        type_names: has(wire::NameDetail::KEY_TYPE_NAMES)
            .then(|| type_names.iter().map(|n| atom(n)).collect()),
        kt_level_names: has(wire::NameDetail::KT_LEVEL_NAMES).then(|| {
            wire::GetNamesValueListKTLevelNames {
                n_levels_per_type: level_names.iter().map(|l| l.len() as u8).collect(),
                kt_level_names: level_names
                    .iter()
                    .flat_map(|l| l.iter())
                    .map(|n| atom(n))
                    .collect(),
            }
        }),
        indicator_names: has(wire::NameDetail::INDICATOR_NAMES).then(Vec::new),
        virtual_mod_names: has(wire::NameDetail::VIRTUAL_MOD_NAMES).then(Vec::new),
        groups: has(wire::NameDetail::GROUP_NAMES)
            .then(|| keymap::GROUP_NAMES.iter().map(|n| atom(n)).collect()),
        key_names: has(wire::NameDetail::KEY_NAMES).then_some(key_names),
        key_aliases: has(wire::NameDetail::KEY_ALIASES).then(Vec::new),
        radio_group_names: has(wire::NameDetail::RG_NAMES).then(Vec::new),
    };
    let n_types = if has(wire::NameDetail::KEY_TYPE_NAMES) || has(wire::NameDetail::KT_LEVEL_NAMES)
    {
        type_names.len() as u8
    } else {
        0
    };
    let groups = if has(wire::NameDetail::GROUP_NAMES) {
        (1u8 << keymap::GROUP_NAMES.len()) - 1
    } else {
        0
    };
    wire::GetNamesReply {
        device_id: DEVICE,
        sequence: 0,
        length: 0,
        min_key_code: MIN_KEYCODE,
        max_key_code: MAX_KEYCODE,
        n_types,
        group_names: groups.into(),
        virtual_mods: 0u16.into(),
        first_key: MIN_KEYCODE,
        n_keys: KEYS,
        indicators: 0,
        n_radio_groups: 0,
        n_key_aliases: 0,
        n_kt_levels: level_names.iter().map(|l| l.len() as u16).sum(),
        value_list,
    }
}

/// The host's modifiers and the group now: StateNotify to who selected it
/// when they changed.
pub(super) fn state_changed(
    state: &mut State,
    mods: ModState,
    group: u8,
    time: u32,
    out: &mut Outbox,
) {
    let mods = mods & 0xff;
    let mut changed = 0u16;
    if mods != state.mods {
        // ModifierState, ModifierBase, CompatState, LookupMods...
        changed |= 0x1 | 0x2 | 0x100 | 0x800 | 0x1000;
    }
    if group != state.group {
        // GroupState, GroupLock.
        changed |= 0x10 | 0x80;
    }
    if changed == 0 {
        return;
    }
    state.mods = mods;
    state.group = group;
    let m = mods as u8;
    let event = wire::StateNotifyEvent {
        response_type: XKB_EVENT,
        xkb_type: wire::STATE_NOTIFY_EVENT,
        sequence: 0,
        time,
        device_id: DEVICE,
        mods: m.into(),
        base_mods: m.into(),
        latched_mods: 0u8.into(),
        locked_mods: 0u8.into(),
        group: group.into(),
        base_group: 0,
        latched_group: 0,
        locked_group: group.into(),
        compat_state: m.into(),
        grab_mods: m.into(),
        compat_grab_mods: m.into(),
        lookup_mods: m.into(),
        compat_loockup_mods: m.into(),
        ptr_btn_state: state.buttons.into(),
        changed: changed.into(),
        keycode: 0,
        event_type: 0,
        request_major: 0,
        request_minor: 0,
    };
    let bytes = event.serialize();
    for (&client, &events) in &state.xkb_events {
        if events & STATE_NOTIFY != 0 {
            out.push((client, bytes.to_vec()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Kind;
    use x11rb_protocol::x11_utils::TryParse;

    /// What libxkbcommon checks of GetMap (src/x11/keymap.c), on our
    /// reply as it parses it.
    #[test]
    fn map_reads_as_libxkbcommon_reads_it() {
        let all = 0xff & !u16::from(wire::MapPart::KEY_BEHAVIORS);
        let bytes = sized(1, map(all).serialize());
        let (m, rest) = wire::GetMapReply::try_parse(&bytes).expect("parses");
        assert!(rest.is_empty());
        assert_eq!(m.first_type, 0);
        let types = m.map.types_rtrn.as_ref().expect("types");
        assert!(types.iter().all(|t| t.num_levels > 0));
        assert!(
            types
                .iter()
                .all(|t| t.map.iter().all(|e| e.level < t.num_levels))
        );
        assert!(m.min_key_code <= m.max_key_code);
        assert!(m.first_key_sym >= m.min_key_code);
        assert!(m.first_key_sym as u32 + m.n_key_syms as u32 <= m.max_key_code as u32 + 1);
        let syms = m.map.syms_rtrn.as_ref().expect("syms");
        assert_eq!(syms.len(), m.n_key_syms as usize);
        for s in syms {
            let groups = (s.group_info & 0x0f) as usize;
            assert!(groups <= 4);
            assert_eq!(s.syms.len(), s.width as usize * groups);
            assert!(
                s.kt_index[..groups]
                    .iter()
                    .all(|&t| (t as usize) < types.len())
            );
        }
        assert_eq!(m.first_key_action, m.min_key_code);
        assert_eq!(
            m.first_key_action as u32 + m.n_key_actions as u32,
            m.max_key_code as u32 + 1
        );
        let actions = m.map.key_actions.as_ref().expect("actions");
        assert_eq!(actions.acts_rtrn_count.len(), m.n_key_actions as usize);
        let modmap = m.map.modmap_rtrn.as_ref().expect("modmap");
        assert!(
            modmap
                .iter()
                .any(|k| k.keycode == 50 && u16::from(k.mods) == 1)
        );
        // The 'a' key: US and Russian.
        let a = &syms[(38 - m.first_key_sym) as usize];
        assert_eq!(a.syms, vec![0x61, 0x41, 0x6c6, 0x6e6]);
        assert_eq!(a.kt_index[..2], [Kind::Alphabetic as u8; 2]);
    }

    #[test]
    fn names_read_as_libxkbcommon_reads_them() {
        let mut state = State::default();
        let bytes = sized(1, names(&mut state, 0x3fff).serialize());
        let (n, rest) = wire::GetNamesReply::try_parse(&bytes).expect("parses");
        assert!(rest.is_empty());
        assert_eq!(n.n_types, 4);
        assert_eq!(n.first_key, MIN_KEYCODE);
        assert_eq!(
            n.first_key as u32 + n.n_keys as u32 - 1,
            n.max_key_code as u32
        );
        let levels = n.value_list.kt_level_names.as_ref().expect("levels");
        let types = types();
        for (t, &count) in types.iter().zip(&levels.n_levels_per_type) {
            assert!(t.num_levels >= count);
        }
        let keys = n.value_list.key_names.as_ref().expect("key names");
        assert_eq!(&keys[(38 - MIN_KEYCODE) as usize].name, b"AC01");
        assert_eq!(n.value_list.groups.as_ref().map(Vec::len), Some(2));
    }
}
