//! What an X request tells of its sender: whether it looks into another
//! client's windows, or acts on them. The same for our own X server, which
//! has every request, and for Xorg, which lets us record some.

use super::Deed;

/// Extensions whose requests are looked at, whatever their opcodes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extension {
    Shm,
    Composite,
    Render,
    XInput,
    XTest,
    Record,
}

/// Whose a window or a pixmap is, to the client that sent the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Root,
    /// Its own.
    Own,
    /// Another client's.
    Other,
    /// Nobody's: there is none.
    None,
}

/// What there is to ask of the display.
pub trait Display {
    fn owner(&self, id: u32) -> Owner;
    fn atom(&self, atom: u32) -> Option<String>;
    /// The sender's window has the keyboard.
    fn has_focus(&self) -> bool;
}

/// What a request does, and to which window (none: the whole screen, or
/// whatever window has the focus).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub deed: Deed,
    pub window: Option<u32>,
}

/// Core requests worth looking at, by opcode.
pub const CORE: &[u8] = &[2, 4, 8, 10, 12, 24, 25, 31, 33, 41, 42, 73, 113];
/// Of [`CORE`] in our own server, too frequent to record from Xorg:
/// CopyArea and CopyPlane.
pub const COPIES: &[u8] = &[62, 63];
/// Extensions' requests worth looking at, by minor opcode.
pub const EXTENSIONS: &[(Extension, u8)] = &[
    (Extension::Shm, 4),
    (Extension::Composite, 6),
    (Extension::Render, 4),
    (Extension::XInput, 46),
    (Extension::XTest, 2),
    (Extension::Record, 5),
];

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const CLIENT_MESSAGE: u8 = 33;

struct Body<'a>(&'a [u8]);

impl Body<'_> {
    fn u8(&self, at: usize) -> u8 {
        self.0.get(at).copied().unwrap_or(0)
    }
    fn u16(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.u8(at), self.u8(at + 1)])
    }
    fn u32(&self, at: usize) -> u32 {
        u32::from(self.u16(at)) | u32::from(self.u16(at + 2)) << 16
    }
}

/// `body`: the request after its header, little-endian. `minor`: the
/// header's second byte.
pub fn look(
    display: &dyn Display,
    extension: Option<Extension>,
    major: u8,
    minor: u8,
    body: &[u8],
) -> Option<Seen> {
    let b = Body(body);
    // To another's window, or the root.
    let there = |deed: Deed, id: u32| match display.owner(id) {
        Owner::Root => Some(Seen { deed, window: None }),
        Owner::Other => Some(Seen {
            deed,
            window: Some(id),
        }),
        Owner::Own | Owner::None => None,
    };
    let to_other = |deed: Deed, id: u32| there(deed, id).filter(|s| s.window.is_some());
    let everywhere = |deed: Deed| Some(Seen { deed, window: None });
    if let Some(extension) = extension {
        return match (extension, minor) {
            // GetImage.
            (Extension::Shm, 4) => there(Deed::Look, b.u32(0)),
            // NameWindowPixmap: a window's picture, kept up to date.
            (Extension::Composite, 6) => there(Deed::Look, b.u32(0)),
            // CreatePicture of a drawable.
            (Extension::Render, 4) => there(Deed::Look, b.u32(4)),
            // SelectEvents: keys, or raw keys, which come whatever window
            // they are for.
            (Extension::XInput, 46) => {
                let window = b.u32(0);
                let mut at = 8;
                let mut keys = false;
                for _ in 0..b.u16(4).min(64) {
                    let mask = b.u32(at + 4);
                    keys |= mask & (1 << 13 | 1 << 14) != 0;
                    keys |= mask & (1 << 2 | 1 << 3) != 0 && display.owner(window) != Owner::Own;
                    at += 4 + usize::from(b.u16(at + 2)) * 4;
                }
                keys.then(|| there(Deed::Listen, window)).flatten()
            }
            // FakeInput.
            (Extension::XTest, 2) => match b.u8(0) {
                KEY_PRESS | KEY_RELEASE => everywhere(Deed::Type),
                4..=6 => everywhere(Deed::Click),
                _ => None,
            },
            // EnableContext: every event and request of other clients.
            (Extension::Record, 5) => everywhere(Deed::Listen),
            _ => None,
        };
    }
    match major {
        // ChangeWindowAttributes: the event mask, with keys in it.
        2 => {
            let mask = b.u32(4);
            let at = 8 + (mask & 0x7ff).count_ones() as usize * 4;
            let keys = mask & (1 << 11) != 0 && b.u32(at) & 3 != 0;
            keys.then(|| there(Deed::Listen, b.u32(0))).flatten()
        }
        // DestroyWindow, MapWindow, UnmapWindow, ConfigureWindow,
        // SetInputFocus, KillClient.
        4 | 8 | 10 | 12 | 42 | 113 => to_other(Deed::Manage, b.u32(0)),
        // ConvertSelection. The app in use pastes; and what is offered
        // (TARGETS) is asked by all.
        24 => {
            let is = |atom: u32, names: &[&str]| {
                let name = display.atom(atom);
                name.is_some_and(|n| names.contains(&n.as_str()))
            };
            let clipboard = is(b.u32(4), &["CLIPBOARD"]);
            let targets = ["TARGETS", "TIMESTAMP", "MULTIPLE", "SAVE_TARGETS"];
            let reads = clipboard && !display.has_focus() && !is(b.u32(8), &targets);
            reads.then_some(Seen {
                deed: Deed::Clipboard,
                window: None,
            })
        }
        // SendEvent.
        25 => {
            let to = b.u32(0);
            let event = &body.get(8..)?;
            let e = Body(event);
            let deed = match e.u8(0) & 0x7f {
                KEY_PRESS | KEY_RELEASE => Deed::Type,
                4..=6 => Deed::Click,
                CLIENT_MESSAGE => {
                    let name = display.atom(e.u32(8))?;
                    return match name.as_str() {
                        // To the window manager, about a window.
                        "_NET_ACTIVE_WINDOW"
                        | "_NET_CLOSE_WINDOW"
                        | "_NET_MOVERESIZE_WINDOW"
                        | "_NET_RESTACK_WINDOW"
                        | "_NET_WM_DESKTOP"
                        | "_NET_WM_STATE"
                        | "WM_CHANGE_STATE" => to_other(Deed::Manage, e.u32(4)),
                        "WM_PROTOCOLS" => {
                            let what = display.atom(e.u32(12))?;
                            let asks = matches!(what.as_str(), "WM_DELETE_WINDOW");
                            asks.then(|| to_other(Deed::Manage, to)).flatten()
                        }
                        _ => None,
                    };
                }
                _ => return None,
            };
            match to {
                // The window under the pointer, or with the focus.
                0 | 1 => (!display.has_focus()).then_some(Seen { deed, window: None }),
                _ => there(deed, to),
            }
        }
        // GrabKeyboard, GrabKey of any key: on the root.
        31 => (display.owner(b.u32(0)) == Owner::Root)
            .then(|| everywhere(Deed::Listen))
            .flatten(),
        33 => (display.owner(b.u32(0)) == Owner::Root && b.u8(6) == 0)
            .then(|| everywhere(Deed::Listen))
            .flatten(),
        // WarpPointer: games do it in their own windows.
        41 => match b.u32(4) {
            0 => (!display.has_focus())
                .then(|| everywhere(Deed::Click))
                .flatten(),
            to => there(Deed::Click, to),
        },
        // CopyArea, CopyPlane, GetImage.
        62 | 63 | 73 => there(Deed::Look, b.u32(0)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1: the root; 0x100…: the sender's; 0x200…: another's.
    struct Fake {
        focus: bool,
    }

    impl Display for Fake {
        fn owner(&self, id: u32) -> Owner {
            match id >> 8 {
                1 => Owner::Own,
                2 => Owner::Other,
                _ if id == 1 => Owner::Root,
                _ => Owner::None,
            }
        }
        fn atom(&self, atom: u32) -> Option<String> {
            let names = [
                "CLIPBOARD",
                "UTF8_STRING",
                "TARGETS",
                "_NET_CLOSE_WINDOW",
                "XdndPosition",
            ];
            names.get(atom as usize).map(|n| n.to_string())
        }
        fn has_focus(&self) -> bool {
            self.focus
        }
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn core(major: u8, body: &[u32]) -> Option<Seen> {
        look(&Fake { focus: false }, None, major, 0, &words(body))
    }

    fn seen(deed: Deed, window: Option<u32>) -> Option<Seen> {
        Some(Seen { deed, window })
    }

    #[test]
    fn pictures() {
        assert_eq!(core(73, &[1, 0, 0]), seen(Deed::Look, None));
        assert_eq!(core(73, &[0x201, 0, 0]), seen(Deed::Look, Some(0x201)));
        assert_eq!(core(73, &[0x101, 0, 0]), None);
        assert_eq!(core(62, &[1, 0x101]), seen(Deed::Look, None));
        let ext = |ext, minor, body: &[u32]| {
            look(&Fake { focus: false }, Some(ext), 130, minor, &words(body))
        };
        assert_eq!(ext(Extension::Shm, 4, &[1]), seen(Deed::Look, None));
        assert_eq!(
            ext(Extension::Render, 4, &[0x102, 0x202]),
            seen(Deed::Look, Some(0x202))
        );
        assert_eq!(ext(Extension::Shm, 1, &[1]), None);
    }

    #[test]
    fn input() {
        let ext = |ext, minor, body: &[u32]| {
            look(&Fake { focus: false }, Some(ext), 130, minor, &words(body))
        };
        assert_eq!(ext(Extension::XTest, 2, &[2]), seen(Deed::Type, None));
        assert_eq!(ext(Extension::XTest, 2, &[6]), seen(Deed::Click, None));
        // Raw keys on the root: one mask of one word.
        let raw = [1, 1, 1 << 16, 1 << 13];
        assert_eq!(ext(Extension::XInput, 46, &raw), seen(Deed::Listen, None));
        // Raw motion alone is no secret, nor are keys of one's own window.
        assert_eq!(ext(Extension::XInput, 46, &[1, 1, 1 << 16, 1 << 17]), None);
        assert_eq!(ext(Extension::XInput, 46, &[0x101, 1, 1 << 16, 4]), None);
        // The event mask after a background.
        assert_eq!(
            core(2, &[1, 1 << 1 | 1 << 11, 0, 1]),
            seen(Deed::Listen, None)
        );
        assert_eq!(core(2, &[1, 1 << 11, 1 << 22]), None);
        // Any key of the root; one key.
        assert_eq!(core(33, &[1, 0x8000]), seen(Deed::Listen, None));
        assert_eq!(core(33, &[1, 0x18_0000]), None);
    }

    #[test]
    fn events_sent() {
        let key = [0x201, 0, 2, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(core(25, &key), seen(Deed::Type, Some(0x201)));
        let close = [1, 0, 33, 0x201, 3, 0, 0, 0, 0, 0];
        assert_eq!(core(25, &close), seen(Deed::Manage, Some(0x201)));
        let own = [1, 0, 33, 0x101, 3, 0, 0, 0, 0, 0];
        assert_eq!(core(25, &own), None);
        let drag = [0x201, 0, 33, 0x201, 4, 0, 0, 0, 0, 0];
        assert_eq!(core(25, &drag), None);
    }

    #[test]
    fn the_clipboard() {
        assert_eq!(core(24, &[0x101, 0, 1, 5, 0]), seen(Deed::Clipboard, None));
        assert_eq!(core(24, &[0x101, 0, 2, 5, 0]), None);
        let pastes = words(&[0x101, 0, 1, 5, 0]);
        assert_eq!(look(&Fake { focus: true }, None, 24, 0, &pastes), None);
    }
}
