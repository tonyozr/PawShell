//! Media, volume and program keys of keyboards and headsets.
//!
//! Windows offers them to the app in front; those it did not take come to
//! the shell as `HSHELL_APPCOMMAND`, pressed or simulated (remote controls
//! such as HASS.Agent do that). Acting on them is the shell's work: without
//! Explorer not even the volume keys do anything by themselves.

use std::sync::OnceLock;
use std::sync::mpsc::{Sender, channel};

use paw_core::MediaCommand;
use windows::Win32::UI::Shell::{
    ASSOCF_NONE, ASSOCSTR, ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE, AssocQueryStringW,
};
use windows::core::{HSTRING, PWSTR};

const MUSIC: &str = ".mp3";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Key {
    Media(MediaCommand),
    /// Steps louder, or quieter.
    Volume(i32),
    Mute,
    MicrophoneMute,
    /// The default program for this protocol or kind of file.
    Program(&'static str),
    Open(&'static str),
}

/// The key in the lParam of the shell hook: `APPCOMMAND_*`; the top four
/// bits of the word say which device it came from. Browser keys (back,
/// refresh, search...) and editing keys mean something only to apps.
fn key(lparam: isize) -> Option<Key> {
    Some(match (lparam >> 16) & 0xFFF {
        7 => Key::Program("http"),
        8 => Key::Mute,
        9 => Key::Volume(-1),
        10 => Key::Volume(1),
        11 => Key::Media(MediaCommand::Next),
        12 => Key::Media(MediaCommand::Previous),
        13 => Key::Media(MediaCommand::Stop),
        14 => Key::Media(MediaCommand::PlayPause),
        15 => Key::Program("mailto"),
        16 => Key::Program(MUSIC),
        17 => Key::Open("shell:MyComputerFolder"),
        18 => Key::Open("calc.exe"),
        24 => Key::MicrophoneMute,
        46 => Key::Media(MediaCommand::Play),
        47 => Key::Media(MediaCommand::Pause),
        49 => Key::Media(MediaCommand::FastForward),
        50 => Key::Media(MediaCommand::Rewind),
        _ => return None,
    })
}

/// A key came. Returns at once; keys are acted on one after another.
pub(crate) fn pressed(lparam: isize) {
    static KEYS: OnceLock<Option<Sender<Key>>> = OnceLock::new();
    let Some(key) = key(lparam) else {
        return;
    };
    let keys = KEYS.get_or_init(|| {
        let (send, keys) = channel();
        std::thread::Builder::new()
            .name("paw-keys".into())
            .spawn(move || {
                for key in keys {
                    act(key);
                }
            })
            .ok()
            .map(|_| send)
    });
    if let Some(keys) = keys {
        let _ = keys.send(key);
    }
}

fn act(key: Key) {
    let done = match key {
        // A player may be slow to answer: the volume does not wait for it.
        Key::Media(command) => {
            std::thread::spawn(move || {
                if let Err(err) = crate::controls::media(command) {
                    log::warn!("media key, {command:?}: {err}");
                }
            });
            return;
        }
        Key::Volume(steps) => crate::audio::step_volume(steps),
        Key::Mute => crate::audio::toggle_muted(),
        Key::MicrophoneMute => crate::audio::toggle_microphone_muted(),
        Key::Program(kind) => {
            // Windows' own Media Player when none was chosen.
            let player = (kind == MUSIC).then(|| "mswindowsmusic:".to_string());
            return open(default_program(kind).or(player));
        }
        Key::Open(what) => return open(Some(what.to_string())),
    };
    if let Err(err) = done {
        log::warn!("{key:?} key: {err}");
    }
}

fn open(command: Option<String>) {
    let Some(command) = command else {
        log::warn!("no program for this key");
        return;
    };
    // Wants COM of another kind than the sound does.
    std::thread::spawn(move || {
        if let Err(err) = crate::system::launch(&command, &[]) {
            log::warn!("program key: {err:#}");
        }
    });
}

/// How to start the default program for a protocol or an extension.
fn default_program(kind: &str) -> Option<String> {
    // Store apps have an id and no program to run by itself.
    match association(kind, ASSOCSTR_APPID) {
        Some(id) if id.contains('!') => Some(format!("shell:AppsFolder\\{id}")),
        // With no default chosen Windows names its "Open with" dialog, which
        // is of no use without a file.
        _ => association(kind, ASSOCSTR_EXECUTABLE)
            .filter(|exe| !exe.to_lowercase().ends_with("\\openwith.exe")),
    }
}

fn association(kind: &str, what: ASSOCSTR) -> Option<String> {
    let mut text = [0u16; 1024];
    let mut len = text.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            what,
            &HSTRING::from(kind),
            None,
            Some(PWSTR(text.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
    }
    let text = String::from_utf16_lossy(&text[..(len as usize).saturating_sub(1)]);
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(key(0xE0000), Some(Key::Media(MediaCommand::PlayPause)));
        // From a remote control, not the keyboard.
        assert_eq!(key(0x102F0000), Some(Key::Media(MediaCommand::Pause)));
        assert_eq!(key(0xA0000), Some(Key::Volume(1)));
        // Browser back is for apps.
        assert_eq!(key(0x10000), None);
    }

    #[test]
    fn finds_programs() {
        // Every Windows has something for web pages.
        assert!(default_program("http").is_some());
    }
}
