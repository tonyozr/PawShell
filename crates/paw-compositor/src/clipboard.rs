//! The clipboard's text, for the shell's X server: X clients copy from
//! Wayland ones and the other way round.

use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use smithay::wayland::selection::data_device::{
    request_data_device_client_selection, set_data_device_selection,
};

use crate::state::Paw;

/// Who has the clipboard.
pub enum Clipboard {
    /// An app, offering these types.
    App(Vec<String>),
    /// We do, for the shell.
    Ours(Arc<str>),
}

/// The names of plain text, the best first.
const TEXT: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

/// No more than this is taken over, nor waited for.
const LONGEST: usize = 64 << 20;
const PATIENCE: Duration = Duration::from_secs(2);

/// Writes on a thread of its own: who reads may be slow.
pub fn give(fd: OwnedFd, text: Arc<str>) {
    let write = move || drop(std::fs::File::from(fd).write_all(text.as_bytes()));
    let _ = std::thread::Builder::new()
        .name("paw-clipboard".into())
        .spawn(write);
}

fn take(mut from: std::io::PipeReader) -> Option<String> {
    let mut all = Vec::new();
    let mut some = [0; 16 * 1024];
    loop {
        let mut poll = libc::pollfd {
            fd: from.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, which is ours.
        let ready = unsafe { libc::poll(&mut poll, 1, PATIENCE.as_millis() as i32) };
        if ready <= 0 || all.len() > LONGEST {
            return None;
        }
        match from.read(&mut some).ok()? {
            0 => return Some(String::from_utf8_lossy(&all).into_owned()),
            len => all.extend_from_slice(&some[..len]),
        }
    }
}

impl Paw {
    pub fn set_clipboard(&mut self, text: String) {
        let text: Arc<str> = text.into();
        let types = TEXT.map(str::to_owned).to_vec();
        self.clipboard = Some(Clipboard::Ours(text.clone()));
        set_data_device_selection::<Paw>(&self.dh, &self.seat, types, text);
    }

    /// Gives `reply` the clipboard's text, when its app has handed it over.
    pub fn read_clipboard(&self, reply: impl FnOnce(Option<String>) + Send + 'static) {
        let types = match &self.clipboard {
            Some(Clipboard::App(types)) => types,
            Some(Clipboard::Ours(text)) => return reply(Some(text.to_string())),
            None => return reply(None),
        };
        let kind = TEXT.iter().find(|t| types.iter().any(|has| has == *t));
        let pipe = kind.and_then(|kind| {
            let (from, to) = std::io::pipe().ok()?;
            request_data_device_client_selection::<Paw>(&self.seat, kind.to_string(), to.into())
                .ok()?;
            Some(from)
        });
        let Some(from) = pipe else {
            return reply(None);
        };
        let _ = std::thread::Builder::new()
            .name("paw-clipboard".into())
            .spawn(move || reply(take(from)));
    }
}
