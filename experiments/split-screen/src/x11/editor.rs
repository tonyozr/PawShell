//! Where the screen is cut: a window over the panel, with a darkened picture
//! of what was there. Nothing changes before Enter.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux,
            EventMask, GrabMode, GrabStatus, PropMode, StackMode, Window, WindowClass,
        },
    },
    wrapper::ConnectionExt as _,
};

use super::{
    canvas::Canvas,
    monitors::{Display, Panel},
    start_session,
};
use crate::{
    knife::Knife,
    layout::{Area, Layout, Node},
};

const RETURN: u32 = 0xff0d;
const KEYPAD_ENTER: u32 = 0xff8d;
const ESCAPE: u32 = 0xff1b;

/// The keys that give one of these symbols, in any layout.
pub fn keycodes(display: &Display, symbols: &[u32]) -> Result<Vec<u8>> {
    let setup = display.conn.setup();
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let map = display.conn.get_keyboard_mapping(first, last - first + 1)?;
    let map = map.reply()?;
    let each = usize::from(map.keysyms_per_keycode).max(1);
    let found = (map.keysyms.chunks(each).enumerate())
        .filter(|(_, of)| of.iter().any(|s| symbols.contains(s)))
        .map(|(i, _)| first + i as u8);
    Ok(found.collect())
}

/// All input goes to the window. The menu that this was started from may
/// have it for a moment still.
fn grab(display: &Display, window: Window) -> Result<()> {
    let c = &display.conn;
    // The line is the pointer.
    let (pixmap, cursor) = (c.generate_id()?, c.generate_id()?);
    c.create_pixmap(1, pixmap, display.root, 1, 1)?;
    let gc = c.generate_id()?;
    c.create_gc(gc, pixmap, &CreateGCAux::new().foreground(0))?;
    let dot = x11rb::protocol::xproto::Rectangle {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    c.poly_fill_rectangle(pixmap, gc, &[dot])?;
    c.create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)?;
    let events = EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS;
    let (mode, now) = (GrabMode::ASYNC, x11rb::CURRENT_TIME);
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let pointer = c
            .grab_pointer(true, window, events, mode, mode, window, cursor, now)?
            .reply()?;
        let keyboard = c.grab_keyboard(true, window, now, mode, mode)?.reply()?;
        if (pointer.status, keyboard.status) == (GrabStatus::SUCCESS, GrabStatus::SUCCESS) {
            return Ok(());
        }
        if Instant::now() > until {
            bail!("Another program holds the pointer or the keyboard.");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Cuts till Enter or Escape. The areas wanted, one whole for none.
fn edit(display: &Display, panel: &Panel) -> Result<Vec<Area>> {
    let c = &display.conn;
    let (rect, whole) = (panel.rect, panel.whole());
    // For the menu to be gone from the picture.
    std::thread::sleep(Duration::from_millis(150));
    let window = c.generate_id()?;
    let mut canvas = Canvas::new(display, window, rect)?;
    // Not a window for the window manager or the shell.
    let values = CreateWindowAux::new()
        .override_redirect(1)
        .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS);
    let (x, y, w, h) = (rect.x as i16, rect.y as i16, rect.w as u16, rect.h as u16);
    let class = WindowClass::INPUT_OUTPUT;
    c.create_window(0, window, display.root, x, y, w, h, 0, class, 0, &values)?;
    // Without corners and a shadow from the compositor.
    let (kind, dock) = (
        display.atom("_NET_WM_WINDOW_TYPE")?,
        display.atom("_NET_WM_WINDOW_TYPE_DOCK")?,
    );
    c.change_property32(PropMode::REPLACE, window, kind, AtomEnum::ATOM, &[dock])?;
    let (class, string) = (AtomEnum::WM_CLASS, AtomEnum::STRING);
    c.change_property8(
        PropMode::REPLACE,
        window,
        class,
        string,
        b"pawsplit\0PawSplit\0",
    )?;
    c.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        string,
        b"Split Screen",
    )?;
    c.map_window(window)?;
    grab(display, window)?;
    let apply = keycodes(display, &[RETURN, KEYPAD_ENTER])?;
    let none = keycodes(display, &[ESCAPE])?;

    let node = Node::from(whole, &panel.areas).unwrap_or(Node::Whole(whole));
    let (x, y) = display.pointer()?;
    let mut knife = Knife::new(node, (x - rect.x, y - rect.y));
    let wanted = 'cut: loop {
        canvas.draw(&knife)?;
        // All that came meanwhile, then it is drawn once.
        let mut next = Some(c.wait_for_event()?);
        while let Some(event) = next {
            match event {
                Event::MotionNotify(e) => knife.moved((e.event_x.into(), e.event_y.into())),
                Event::ButtonPress(e) => {
                    let at = (e.event_x.into(), e.event_y.into());
                    match e.detail {
                        1 => knife.cut(at),
                        3 => knife.join(at),
                        _ => {}
                    }
                }
                Event::KeyPress(e) if apply.contains(&e.detail) => break 'cut knife.node.areas(),
                Event::KeyPress(e) if none.contains(&e.detail) => break 'cut vec![whole],
                Event::Expose(_) => {
                    // What was above it is to be below.
                    let above = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
                    c.configure_window(window, &above)?;
                    canvas.forget();
                }
                _ => {}
            }
            next = c.poll_for_event()?;
        }
    };
    c.destroy_window(window)?;
    c.ungrab_pointer(x11rb::CURRENT_TIME)?;
    c.ungrab_keyboard(x11rb::CURRENT_TIME)?;
    c.sync()?;
    Ok(wanted)
}

/// Whether this is the only editor; it is then, till it ends.
fn alone(display: &Display) -> Result<bool> {
    let c = &display.conn;
    c.grab_server()?;
    let selection = display.atom("_PAWSPLIT_EDITOR")?;
    let there = c.get_selection_owner(selection)?.reply()?.owner != x11rb::NONE;
    if !there {
        let window = c.generate_id()?;
        let none = CreateWindowAux::new();
        let class = WindowClass::INPUT_ONLY;
        c.create_window(0, window, display.root, -1, -1, 1, 1, 0, class, 0, &none)?;
        c.set_selection_owner(window, selection, x11rb::CURRENT_TIME)?;
    }
    c.ungrab_server()?;
    c.flush()?;
    Ok(!there)
}

/// Lets the user cut a panel, one editor at a time. The areas, if they are
/// others than there were and to be made.
pub fn ask(display: &Display, panel: &Panel, only: bool) -> Result<Option<Layout>> {
    if !alone(display)? {
        return Ok(None);
    }
    let areas = edit(display, panel)?;
    let tear = false;
    let wanted = Layout { areas, tear };
    println!("{}", wanted.text());
    let other = wanted.areas != panel.areas;
    Ok((other && !only).then_some(wanted))
}

pub fn run(display: &Display, only: bool) -> Result<()> {
    let mut panel = display.panel_with_pointer()?;
    let Some(wanted) = ask(display, &panel, only)? else {
        return Ok(());
    };
    display.split(&mut panel, &wanted.areas)?;
    if panel.is_split() {
        start_session()?;
    }
    Ok(())
}
