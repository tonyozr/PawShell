//! The shell's shortcuts ([`paw_core::shortcuts`]) as the compositor has
//! them: keysyms.

use paw_core::MediaCommand;
use paw_core::media_keys::MediaKey;
use paw_core::shortcuts::{Chord, Key};

use crate::ipc::Combo;

const NAMED: [(Key, u32); 16] = [
    (Key::Tab, 0xff09),
    (Key::Space, 0x20),
    (Key::Enter, 0xff0d),
    (Key::Esc, 0xff1b),
    (Key::Backspace, 0xff08),
    (Key::Delete, 0xffff),
    (Key::Insert, 0xff63),
    (Key::Home, 0xff50),
    (Key::Left, 0xff51),
    (Key::Up, 0xff52),
    (Key::Right, 0xff53),
    (Key::Down, 0xff54),
    (Key::PageUp, 0xff55),
    (Key::PageDown, 0xff56),
    (Key::End, 0xff57),
    (Key::PrintScreen, 0xff61),
];

/// The keys that do things, by their keysyms (`XF86…`).
const MEDIA: [(u32, MediaKey); 15] = [
    (0x1008_ff11, MediaKey::VolumeDown),
    (0x1008_ff12, MediaKey::Mute),
    (0x1008_ff13, MediaKey::VolumeUp),
    (0x1008_ff14, MediaKey::Player(MediaCommand::PlayPause)),
    (0x1008_ff15, MediaKey::Player(MediaCommand::Stop)),
    (0x1008_ff16, MediaKey::Player(MediaCommand::Previous)),
    (0x1008_ff17, MediaKey::Player(MediaCommand::Next)),
    (0x1008_ff31, MediaKey::Player(MediaCommand::Pause)),
    (0x1008_ffb2, MediaKey::MicrophoneMute),
    (0x1008_ff02, MediaKey::BrightnessUp),
    (0x1008_ff03, MediaKey::BrightnessDown),
    (0x1008_ff2c, MediaKey::Eject),
    (0x1008_ff4a, MediaKey::Overview),
    (0x1008_ff4b, MediaKey::Apps),
    (0x1008_ff1b, MediaKey::Apps),
];

/// Ctrl+Shift+Esc: the task manager.
pub const TASK_MANAGER: Combo = Combo {
    sup: false,
    ctrl: true,
    alt: false,
    shift: true,
    sym: 0xff1b,
};

pub fn combo(chord: Chord) -> Combo {
    let sym = match chord.key {
        // Keysyms of Latin 1 are its codes.
        Key::Char(c) => c as u32,
        Key::F(n) => 0xffbd + u32::from(n),
        key => NAMED.iter().find(|(k, _)| *k == key).map_or(0, |n| n.1),
    };
    Combo {
        sup: chord.sup,
        ctrl: chord.ctrl,
        alt: chord.alt,
        shift: chord.shift,
        sym,
    }
}

pub fn chord(combo: Combo) -> Option<Chord> {
    let key = match combo.sym {
        0xffbe..=0xffd5 => Key::F((combo.sym - 0xffbd) as u8),
        sym => match NAMED.iter().find(|(_, s)| *s == sym) {
            Some((key, _)) => *key,
            None => Key::Char(char::from_u32(sym).filter(char::is_ascii_graphic)?),
        },
    };
    Some(Chord {
        sup: combo.sup,
        ctrl: combo.ctrl,
        alt: combo.alt,
        shift: combo.shift,
        key,
    })
}

pub fn media(combo: Combo) -> Option<MediaKey> {
    MEDIA.iter().find(|(sym, _)| *sym == combo.sym).map(|m| m.1)
}

/// The media keys, alone.
pub fn media_combos() -> impl Iterator<Item = Combo> {
    MEDIA.iter().map(|(sym, _)| Combo {
        sup: false,
        ctrl: false,
        alt: false,
        shift: false,
        sym: *sym,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_there_and_back() {
        let named = NAMED.iter().map(|n| n.0);
        let keys = named.chain([Key::Char('a'), Key::Char('`'), Key::F(1), Key::F(24)]);
        for key in keys {
            let it = Chord::new(key).ctrl().shift();
            assert_eq!(chord(combo(it)), Some(it));
        }
        assert_eq!(chord(media_combos().next().unwrap()), None);
    }
}
