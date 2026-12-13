//! The keyboard: keycodes as Xorg numbers them (evdev + 8) with XKB's key
//! names, and two groups, US and Russian (ЙЦУКЕН). XKB clients get it all
//! (server::xkb); core clients get four keysyms per keycode.
//!
//! The host names keys the way GPUI does: "enter", "f5", or the character
//! the key gives in the host's layout ("a", "ф", "!"). `press` finds the
//! key and the group and shift that give it.

use std::sync::OnceLock;

pub(crate) const MIN_KEYCODE: u8 = 8;
pub(crate) const MAX_KEYCODE: u8 = 255;

/// The groups, in order.
pub(crate) const GROUP_NAMES: [&str; 2] = ["English (US)", "Russian"];

pub(crate) const SHIFT: u16 = 0x1;
pub(crate) const LOCK: u16 = 0x2;
pub(crate) const CONTROL: u16 = 0x4;
pub(crate) const MOD1: u16 = 0x8;
pub(crate) const MOD2: u16 = 0x10;
pub(crate) const MOD4: u16 = 0x40;

/// Keys that give characters: XKB name, keycode, then plain and shifted
/// in the US group and in the Russian one.
const PRINTING: &[(&str, u8, [char; 4])] = &[
    ("TLDE", 49, ['`', '~', 'ё', 'Ё']),
    ("AE01", 10, ['1', '!', '1', '!']),
    ("AE02", 11, ['2', '@', '2', '"']),
    ("AE03", 12, ['3', '#', '3', '№']),
    ("AE04", 13, ['4', '$', '4', ';']),
    ("AE05", 14, ['5', '%', '5', '%']),
    ("AE06", 15, ['6', '^', '6', ':']),
    ("AE07", 16, ['7', '&', '7', '?']),
    ("AE08", 17, ['8', '*', '8', '*']),
    ("AE09", 18, ['9', '(', '9', '(']),
    ("AE10", 19, ['0', ')', '0', ')']),
    ("AE11", 20, ['-', '_', '-', '_']),
    ("AE12", 21, ['=', '+', '=', '+']),
    ("AD01", 24, ['q', 'Q', 'й', 'Й']),
    ("AD02", 25, ['w', 'W', 'ц', 'Ц']),
    ("AD03", 26, ['e', 'E', 'у', 'У']),
    ("AD04", 27, ['r', 'R', 'к', 'К']),
    ("AD05", 28, ['t', 'T', 'е', 'Е']),
    ("AD06", 29, ['y', 'Y', 'н', 'Н']),
    ("AD07", 30, ['u', 'U', 'г', 'Г']),
    ("AD08", 31, ['i', 'I', 'ш', 'Ш']),
    ("AD09", 32, ['o', 'O', 'щ', 'Щ']),
    ("AD10", 33, ['p', 'P', 'з', 'З']),
    ("AD11", 34, ['[', '{', 'х', 'Х']),
    ("AD12", 35, [']', '}', 'ъ', 'Ъ']),
    ("AC01", 38, ['a', 'A', 'ф', 'Ф']),
    ("AC02", 39, ['s', 'S', 'ы', 'Ы']),
    ("AC03", 40, ['d', 'D', 'в', 'В']),
    ("AC04", 41, ['f', 'F', 'а', 'А']),
    ("AC05", 42, ['g', 'G', 'п', 'П']),
    ("AC06", 43, ['h', 'H', 'р', 'Р']),
    ("AC07", 44, ['j', 'J', 'о', 'О']),
    ("AC08", 45, ['k', 'K', 'л', 'Л']),
    ("AC09", 46, ['l', 'L', 'д', 'Д']),
    ("AC10", 47, [';', ':', 'ж', 'Ж']),
    ("AC11", 48, ['\'', '"', 'э', 'Э']),
    ("BKSL", 51, ['\\', '|', '\\', '/']),
    ("AB01", 52, ['z', 'Z', 'я', 'Я']),
    ("AB02", 53, ['x', 'X', 'ч', 'Ч']),
    ("AB03", 54, ['c', 'C', 'с', 'С']),
    ("AB04", 55, ['v', 'V', 'м', 'М']),
    ("AB05", 56, ['b', 'B', 'и', 'И']),
    ("AB06", 57, ['n', 'N', 'т', 'Т']),
    ("AB07", 58, ['m', 'M', 'ь', 'Ь']),
    ("AB08", 59, [',', '<', 'б', 'Б']),
    ("AB09", 60, ['.', '>', 'ю', 'Ю']),
    ("AB10", 61, ['/', '?', '.', ',']),
];

/// Keys with one keysym in every group: the host's name for them (empty:
/// the host never names it), XKB name, keycode, keysym, modifier.
const NAMED: &[(&str, &str, u8, u32, u16)] = &[
    ("escape", "ESC", 9, 0xff1b, 0),
    ("backspace", "BKSP", 22, 0xff08, 0),
    ("tab", "TAB", 23, 0xff09, 0),
    ("enter", "RTRN", 36, 0xff0d, 0),
    ("control", "LCTL", 37, 0xffe3, CONTROL),
    ("shift", "LFSH", 50, 0xffe1, SHIFT),
    ("", "RTSH", 62, 0xffe2, SHIFT),
    ("alt", "LALT", 64, 0xffe9, MOD1),
    ("space", "SPCE", 65, 0x20, 0),
    ("capslock", "CAPS", 66, 0xffe5, LOCK),
    ("f1", "FK01", 67, 0xffbe, 0),
    ("f2", "FK02", 68, 0xffbf, 0),
    ("f3", "FK03", 69, 0xffc0, 0),
    ("f4", "FK04", 70, 0xffc1, 0),
    ("f5", "FK05", 71, 0xffc2, 0),
    ("f6", "FK06", 72, 0xffc3, 0),
    ("f7", "FK07", 73, 0xffc4, 0),
    ("f8", "FK08", 74, 0xffc5, 0),
    ("f9", "FK09", 75, 0xffc6, 0),
    ("f10", "FK10", 76, 0xffc7, 0),
    ("numlock", "NMLK", 77, 0xff7f, MOD2),
    ("scrolllock", "SCLK", 78, 0xff14, 0),
    ("f11", "FK11", 95, 0xffc8, 0),
    ("f12", "FK12", 96, 0xffc9, 0),
    ("", "RCTL", 105, 0xffe4, CONTROL),
    ("printscreen", "PRSC", 107, 0xff61, 0),
    ("", "RALT", 108, 0xffea, MOD1),
    ("home", "HOME", 110, 0xff50, 0),
    ("up", "UP", 111, 0xff52, 0),
    ("pageup", "PGUP", 112, 0xff55, 0),
    ("left", "LEFT", 113, 0xff51, 0),
    ("right", "RGHT", 114, 0xff53, 0),
    ("end", "END", 115, 0xff57, 0),
    ("down", "DOWN", 116, 0xff54, 0),
    ("pagedown", "PGDN", 117, 0xff56, 0),
    ("insert", "INS", 118, 0xff63, 0),
    ("delete", "DELE", 119, 0xffff, 0),
    ("pause", "PAUS", 127, 0xff13, 0),
    ("platform", "LWIN", 133, 0xffeb, MOD4),
    ("", "RWIN", 134, 0xffec, MOD4),
    ("menu", "COMP", 135, 0xff67, 0),
    ("back", "I166", 166, 0x1008_ff26, 0),
    ("forward", "I167", 167, 0x1008_ff27, 0),
    ("f13", "FK13", 191, 0xffca, 0),
    ("f14", "FK14", 192, 0xffcb, 0),
    ("f15", "FK15", 193, 0xffcc, 0),
    ("f16", "FK16", 194, 0xffcd, 0),
    ("f17", "FK17", 195, 0xffce, 0),
    ("f18", "FK18", 196, 0xffcf, 0),
    ("f19", "FK19", 197, 0xffd0, 0),
    ("f20", "FK20", 198, 0xffd1, 0),
    ("f21", "FK21", 199, 0xffd2, 0),
    ("f22", "FK22", 200, 0xffd3, 0),
    ("f23", "FK23", 201, 0xffd4, 0),
    ("f24", "FK24", 202, 0xffd5, 0),
];

/// How a group of a key picks its level (XKB's canonical key types, in
/// their order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// One level.
    One = 0,
    /// Shift: the second level.
    Two = 1,
    /// Shift or Caps Lock: the second level.
    Alphabetic = 2,
}

/// A key as XKB has it.
#[derive(Clone, Debug)]
pub(crate) struct Key {
    pub code: u8,
    /// XKB's name (up to four characters).
    pub name: &'static str,
    /// Per group: its kind and keysyms (one per level).
    pub groups: Vec<(Kind, Vec<u32>)>,
    /// The modifier it is (0: none).
    pub modifier: u16,
}

/// Every key, by keycode.
pub(crate) fn keys() -> &'static [Key] {
    static KEYS: OnceLock<Vec<Key>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys: Vec<Key> = NAMED
            .iter()
            .map(|&(_, name, code, sym, modifier)| Key {
                code,
                name,
                groups: vec![(Kind::One, vec![sym])],
                modifier,
            })
            .collect();
        for &(name, code, c) in PRINTING {
            let group = |plain: char, shifted: char| {
                let kind = if plain.is_alphabetic() && plain.to_uppercase().eq([shifted]) {
                    Kind::Alphabetic
                } else {
                    Kind::Two
                };
                (kind, vec![keysym(plain), keysym(shifted)])
            };
            let mut groups = vec![group(c[0], c[1]), group(c[2], c[3])];
            if groups[0] == groups[1] {
                // The same in both: one group serves (out-of-range groups
                // wrap to it).
                groups.truncate(1);
            }
            keys.push(Key {
                code,
                name,
                groups,
                modifier: 0,
            });
        }
        keys.sort_by_key(|k| k.code);
        keys
    })
}

/// The keysym of a character.
pub(crate) fn keysym(c: char) -> u32 {
    const LOWER: &str = "юабцдефгхийклмнопярстужвьызшэщчъ";
    const UPPER: &str = "ЮАБЦДЕФГХИЙКЛМНОПЯРСТУЖВЬЫЗШЭЩЧЪ";
    let cp = c as u32;
    if (0x20..0x7f).contains(&cp) || (0xa0..0x100).contains(&cp) {
        return cp;
    }
    if let Some(i) = LOWER.chars().position(|l| l == c) {
        return 0x6c0 + i as u32;
    }
    if let Some(i) = UPPER.chars().position(|u| u == c) {
        return 0x6e0 + i as u32;
    }
    match c {
        'ё' => 0x6a3,
        'Ё' => 0x6b3,
        '№' => 0x6b0,
        _ => 0x0100_0000 | cp,
    }
}

/// The core keyboard mapping of a keycode: US plain, shifted, Russian
/// plain, shifted (NoSymbol where there is none).
pub(crate) fn keysyms(keycode: u8) -> [u32; 4] {
    let Some(key) = keys().iter().find(|k| k.code == keycode) else {
        return [0; 4];
    };
    let mut out = [0; 4];
    for g in 0..2 {
        let (_, syms) = &key.groups[g.min(key.groups.len() - 1)];
        out[g * 2] = syms[0];
        out[g * 2 + 1] = syms.get(1).copied().unwrap_or(0);
    }
    out
}

/// GetModifierMapping: two keycodes for each of Shift, Lock, Control,
/// Mod1..Mod5 (0: none).
pub(crate) fn modifier_keycodes() -> [u8; 16] {
    let mut out = [0; 16];
    for key in keys().iter().filter(|k| k.modifier != 0) {
        let m = key.modifier.trailing_zeros() as usize;
        if out[m * 2] == 0 {
            out[m * 2] = key.code;
        } else {
            out[m * 2 + 1] = key.code;
        }
    }
    out
}

/// What the host's key is in X.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Press {
    pub code: u8,
    /// Shift gives it (the host folded Shift into the name: "!" for
    /// Shift+1).
    pub shift: bool,
    /// The group it needs, when that is not the current one.
    pub group: Option<u8>,
}

/// The key the host names `name`, with `group` current.
pub(crate) fn press(name: &str, group: u8) -> Option<Press> {
    let lower = name.to_lowercase();
    if let Some(&(_, _, code, ..)) = NAMED.iter().find(|n| !n.0.is_empty() && n.0 == lower) {
        return Some(Press {
            code,
            shift: false,
            group: None,
        });
    }
    let mut chars = name.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    // Letters come lowercase, with Shift left as it was; other characters
    // come as Shift made them.
    let (c, levels) = if c.is_alphabetic() {
        (c.to_lowercase().next().unwrap_or(c), 0..1)
    } else {
        (c, 0..2)
    };
    let current = (group as usize).min(1);
    for g in [current, 1 - current] {
        for &(_, code, chars) in PRINTING {
            if let Some(level) = levels.clone().find(|&l| chars[g * 2 + l] == c) {
                return Some(Press {
                    code,
                    shift: level == 1,
                    group: (g != current).then_some(g as u8),
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names() {
        let p = |name, group| press(name, group);
        assert_eq!(
            p("a", 0),
            Some(Press {
                code: 38,
                shift: false,
                group: None
            })
        );
        // Russian letters switch to the Russian group, Latin ones back.
        assert_eq!(p("ф", 0).map(|p| (p.code, p.group)), Some((38, Some(1))));
        assert_eq!(p("Ф", 1).map(|p| (p.code, p.group)), Some((38, None)));
        assert_eq!(p("q", 1).map(|p| (p.code, p.group)), Some((24, Some(0))));
        // Shifted characters: Shift and the key; the current group first.
        assert_eq!(p("!", 0).map(|p| (p.code, p.shift)), Some((10, true)));
        assert_eq!(p("\"", 0).map(|p| (p.code, p.shift)), Some((48, true)));
        assert_eq!(p("\"", 1).map(|p| (p.code, p.shift)), Some((11, true)));
        assert_eq!(p("Enter", 1).map(|p| p.code), Some(36));
        assert_eq!(p("ü", 0), None);
    }

    #[test]
    fn mapping() {
        assert_eq!(keysyms(38), [0x61, 0x41, 0x6c6, 0x6e6]);
        assert_eq!(keysyms(9), [0xff1b, 0, 0xff1b, 0]);
        assert_eq!(keysym('ю'), 0x6c0);
        assert_eq!(keysym('Ъ'), 0x6ff);
        let mods = modifier_keycodes();
        assert_eq!(&mods[..2], &[50, 62]);
        assert_eq!(&mods[12..14], &[133, 134]);
        // Keycodes are unique.
        let mut codes: Vec<u8> = keys().iter().map(|k| k.code).collect();
        codes.dedup();
        assert_eq!(codes.len(), keys().len());
    }
}
