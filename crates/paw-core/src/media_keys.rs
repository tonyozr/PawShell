//! Keys for volume, players, brightness and the like, as far as they come to
//! the shell itself (X11: `paw_x11::input`). On Windows they come through
//! the shell hook instead (`paw_win32::app_keys`).
//!
//! Which key sends what is the keyboard's and its driver's business.

use crate::MediaCommand;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKey {
    BrightnessDown,
    BrightnessUp,
    Overview,
    Apps,
    MicrophoneMute,
    Player(MediaCommand),
    Mute,
    VolumeDown,
    VolumeUp,
    Eject,
}

impl MediaKey {
    /// Goes on while the key is held.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            MediaKey::BrightnessDown
                | MediaKey::BrightnessUp
                | MediaKey::VolumeDown
                | MediaKey::VolumeUp
        )
    }
}
