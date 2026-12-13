//! Prints the X window tree two levels deep: map state, depth, geometry,
//! class and type of each window, top of the stack last.
//! `DISPLAY=:5 cargo run -p paw-x11 --example tree`

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, Window};

fn main() -> anyhow::Result<()> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let ty = conn
        .intern_atom(false, b"_NET_WM_WINDOW_TYPE")?
        .reply()?
        .atom;
    let describe = |w: Window, depth: usize| -> anyhow::Result<()> {
        let attrs = conn.get_window_attributes(w)?.reply()?;
        let geo = conn.get_geometry(w)?.reply()?;
        let class = conn
            .get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64)?
            .reply()?
            .value;
        let class = String::from_utf8_lossy(&class).replace('\0', " ");
        let types: Vec<String> = conn
            .get_property(false, w, ty, AtomEnum::ATOM, 0, 8)?
            .reply()?
            .value32()
            .into_iter()
            .flatten()
            .filter_map(|a| conn.get_atom_name(a).ok()?.reply().ok())
            .map(|r| String::from_utf8_lossy(&r.name).replace("_NET_WM_WINDOW_TYPE_", ""))
            .collect();
        if attrs.map_state != x11rb::protocol::xproto::MapState::UNMAPPED || depth == 0 {
            println!(
                "{}{w:#x} {:?} or={} depth={} {}x{}+{}+{} {} {}",
                "    ".repeat(depth),
                attrs.map_state,
                attrs.override_redirect,
                geo.depth,
                geo.width,
                geo.height,
                geo.x,
                geo.y,
                class.trim(),
                types.join(",")
            );
        }
        Ok(())
    };
    for w in conn.query_tree(root)?.reply()?.children {
        let attrs = conn.get_window_attributes(w)?.reply()?;
        if attrs.map_state == x11rb::protocol::xproto::MapState::UNMAPPED {
            continue;
        }
        describe(w, 0)?;
        for c in conn.query_tree(w)?.reply()?.children {
            describe(c, 1)?;
        }
    }
    Ok(())
}
