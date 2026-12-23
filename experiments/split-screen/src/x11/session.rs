//! Holds the splits. The X server would keep them without it, but not fit
//! them when a panel changes its mode, or goes.

use std::time::Duration;

use anyhow::Result;
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        randr::{ConnectionExt as _, NotifyMask},
        xproto::{ConnectionExt as _, CreateWindowAux, GrabMode, ModMask, WindowClass},
    },
};

use super::{
    editor::keycodes,
    monitors::{Display, Panel},
};
use crate::layout::{Area, fit};

const F12: u32 = 0xffc9;

/// When Xinerama keeps the screens it had (see `Display::xinerama_differs`).
const UNSEEN: &str = "The window manager does not see the areas: the graphics \
    driver tells it of the screens by itself (Xinerama), not of RandR's monitors. \
    Programs see them, but windows are placed and maximized as if the screen were not split. \
    The driver may have an option in xorg.conf that leaves Xinerama to the X server: \
    see Split Screen's README.";

/// A split as it was made, to fit it from there each time.
struct Made {
    name: String,
    areas: Vec<Area>,
    size: (i32, i32),
    /// The areas as they were fitted last.
    now: Vec<Area>,
}

impl Made {
    fn of(panel: &Panel) -> Self {
        Made {
            name: panel.name.clone(),
            areas: panel.areas.clone(),
            size: panel.made_for(),
            now: panel.areas.clone(),
        }
    }
}

/// Puts the splits where their panels are now. Tells how many there are.
fn follow(display: &Display, made: &mut Vec<Made>) -> Result<usize> {
    let all = display.panels()?;
    let mut panels = all.clone();
    panels.retain(Panel::is_split);
    made.retain(|m| panels.iter().any(|p| p.name == m.name));
    let mut left = 0;
    for panel in &mut panels {
        let at = match made.iter().position(|m| m.name == panel.name) {
            Some(at) => at,
            None => {
                made.push(Made::of(panel));
                made.len() - 1
            }
        };
        let known = &mut made[at];
        if known.now != panel.areas {
            // The editor was there.
            *known = Made::of(panel);
        }
        let size = (panel.rect.w, panel.rect.h);
        let wanted = (panel.lit)
            .then(|| fit(&known.areas, known.size, size))
            .flatten();
        let Some(wanted) = wanted else {
            println!("{}: no longer to be split", panel.name);
            display.split(panel, &[])?;
            continue;
        };
        left += 1;
        let placed = panel.corner == (panel.rect.x, panel.rect.y);
        if wanted != panel.areas || !placed || !display.claims_right(panel, &all)? {
            println!("{}: fitted to {}x{}", panel.name, size.0, size.1);
            display.split(panel, &wanted)?;
            known.now = wanted;
        }
    }
    Ok(left)
}

pub fn hold(display: &Display) -> Result<()> {
    let (c, root) = (&display.conn, display.root);
    // The one that has the selection holds; the one before it ends.
    let window = c.generate_id()?;
    let none = CreateWindowAux::new();
    let class = WindowClass::INPUT_ONLY;
    c.create_window(0, window, root, -1, -1, 1, 1, 0, class, 0, &none)?;
    let selection = display.atom("_PAWSPLIT_SESSION")?;
    c.set_selection_owner(window, selection, x11rb::CURRENT_TIME)?;

    let changes = NotifyMask::SCREEN_CHANGE | NotifyMask::CRTC_CHANGE | NotifyMask::OUTPUT_CHANGE;
    c.randr_select_input(root, changes)?;
    let keys = keycodes(display, &[F12])?;
    let modifiers = ModMask::CONTROL | ModMask::M1 | ModMask::SHIFT;
    // Also with Caps Lock and Num Lock on.
    let locks = [
        ModMask::from(0u16),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ];
    for &key in &keys {
        for lock in locks {
            let mode = GrabMode::ASYNC;
            let grab = c.grab_key(false, root, modifiers | lock, key, mode, mode)?;
            // The holder before this one may have it for a moment still.
            if grab.check().is_err() {
                std::thread::sleep(Duration::from_millis(200));
                let again = c.grab_key(false, root, modifiers | lock, key, mode, mode)?;
                if again.check().is_err() {
                    eprintln!("Ctrl+Alt+Shift+F12 is taken by another program");
                }
            }
        }
    }

    let mut made = Vec::new();
    let mut told = false;
    while follow(display, &mut made)? > 0 {
        if !told && display.xinerama_differs()? {
            told = true;
            eprintln!("{UNSEEN}");
            super::tell(UNSEEN);
        }
        let mut next = Some(c.wait_for_event()?);
        let mut settled = false;
        while let Some(event) = next {
            match event {
                Event::KeyPress(_) => return display.end_all(),
                Event::SelectionClear(e) if e.selection == selection => return Ok(()),
                _ => {}
            }
            next = c.poll_for_event()?;
            if next.is_none() && !settled {
                // One change comes as several.
                std::thread::sleep(Duration::from_millis(200));
                settled = true;
                next = c.poll_for_event()?;
            }
        }
    }
    Ok(())
}
