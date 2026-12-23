//! Small pictures of the windows of other desktops, taken ahead: the
//! overview has something to show as it opens, and puts new ones in their
//! place then. One at a time, and only after windows went out of sight.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::Result;
use x11rb::protocol::xproto::Window;

use crate::x::{Shot, X};

/// Windows and the user have other things to do right after a change.
const REST: Duration = Duration::from_millis(1500);
/// Between two pictures.
const PACE: Duration = Duration::from_millis(250);
/// Windows elsewhere are looked for this often.
const LOOK: Duration = Duration::from_secs(2);

struct Kept {
    /// None if it could not be had.
    shot: Option<Shot>,
    /// The visit it was taken on.
    visit: u32,
}

pub struct Album {
    kept: HashMap<Window, Kept>,
    desktop: usize,
    /// How many times desktops were changed.
    visit: u32,
    next: Instant,
}

impl Album {
    pub fn new() -> Album {
        Album {
            kept: HashMap::new(),
            desktop: 0,
            visit: 0,
            next: Instant::now() + REST,
        }
    }

    /// Takes the next picture, if it is time and one is missing.
    pub fn tend(&mut self, x: &X) -> Result<()> {
        // Only PawShell's server can read windows that are not shown.
        if !x.paw || Instant::now() < self.next {
            return Ok(());
        }
        let desktop = x.desktops().1;
        if desktop != self.desktop {
            self.desktop = desktop;
            self.visit += 1;
            self.next = Instant::now() + REST;
            return Ok(());
        }
        let elsewhere = x.words(x.root, x.a._PAW_CLIENT_LIST_ELSEWHERE);
        let here = x.words(x.root, x.a._NET_CLIENT_LIST);
        let gone = |w: &Window| !elsewhere.contains(w) && !here.contains(w);
        for (_, old) in self.kept.extract_if(|w, _| gone(w)) {
            if let Some(shot) = old.shot {
                x.forget(shot)?;
            }
        }
        let visit = self.visit;
        let old = |w: &&Window| self.kept.get(w).is_none_or(|k| k.visit != visit);
        let Some(&window) = elsewhere.iter().find(old) else {
            self.next = Instant::now() + LOOK;
            return Ok(());
        };
        let shot = x.shot(window)?;
        self.keep(x, window, shot)?;
        self.next = Instant::now() + PACE;
        Ok(())
    }

    /// Keeps a picture, small. If there is none, the one before stays.
    pub fn keep(&mut self, x: &X, window: Window, shot: Option<Shot>) -> Result<()> {
        let small = shot.map(|shot| x.shrink(shot)).transpose()?;
        let visit = self.visit;
        let kept = (self.kept.entry(window)).or_insert(Kept { shot: None, visit });
        kept.visit = visit;
        if small.is_some()
            && let Some(old) = std::mem::replace(&mut kept.shot, small)
        {
            x.forget(old)?;
        }
        Ok(())
    }

    /// Gives a picture away; [`Album::keep`] has it back.
    pub fn lend(&mut self, window: Window) -> Option<Shot> {
        self.kept.get_mut(&window)?.shot.take()
    }

    /// Pictures are taken now by somebody else.
    pub fn pause(&mut self) {
        self.next = Instant::now() + REST;
    }
}
