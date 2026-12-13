//! An X client to try the server with (any X server, in fact):
//!
//! ```text
//! cargo run -p paw-xserver --example xclient                 list the windows
//! cargo run -p paw-xserver --example xclient -- move ID X Y [W H]
//! cargo run -p paw-xserver --example xclient -- shot ID out.png
//! cargo run -p paw-xserver --example xclient -- minimize|restore|raise|focus ID
//! ```
//!
//! `DISPLAY` says which server; IDs as the list prints them (0x...).

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, ImageFormat, InputFocus, StackMode,
};

fn main() -> anyhow::Result<()> {
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let id = |i: usize| -> anyhow::Result<u32> {
        let s = args.get(i).map(String::as_str).unwrap_or_default();
        Ok(u32::from_str_radix(s.trim_start_matches("0x"), 16)?)
    };
    let num = |i: usize| args.get(i).and_then(|s| s.parse::<i32>().ok());
    match args.first().map(String::as_str) {
        None | Some("list") => list(&conn, root)?,
        Some("move") => {
            let mut aux = ConfigureWindowAux::new().x(num(2)).y(num(3));
            if let (Some(w), Some(h)) = (num(4), num(5)) {
                aux = aux.width(w as u32).height(h as u32);
            }
            conn.configure_window(id(1)?, &aux)?.check()?;
        }
        Some("raise") => {
            let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
            conn.configure_window(id(1)?, &aux)?.check()?;
        }
        Some("minimize") => conn.unmap_window(id(1)?)?.check()?,
        Some("restore") => conn.map_window(id(1)?)?.check()?,
        Some("focus") => conn
            .set_input_focus(InputFocus::PARENT, id(1)?, 0u32)?
            .check()?,
        Some("shot") => {
            let window = id(1)?;
            let out = args.get(2).cloned().unwrap_or_else(|| "shot.png".into());
            let geo = conn.get_geometry(window)?.reply()?;
            let image = conn
                .get_image(
                    ImageFormat::Z_PIXMAP,
                    window,
                    0,
                    0,
                    geo.width,
                    geo.height,
                    !0,
                )?
                .reply()?;
            // BGRX -> RGBA.
            let rgba: Vec<u8> = image
                .data
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0], 255])
                .collect();
            image::RgbaImage::from_raw(geo.width as u32, geo.height as u32, rgba)
                .ok_or_else(|| anyhow::anyhow!("short image"))?
                .save(&out)?;
            println!("{}x{} saved to {out}", geo.width, geo.height);
        }
        Some(other) => anyhow::bail!("unknown command {other}"),
    }
    Ok(())
}

fn list(conn: &impl Connection, root: u32) -> anyhow::Result<()> {
    let setup = conn.setup();
    let vendor = String::from_utf8_lossy(&setup.vendor);
    let s = &setup.roots[0];
    println!(
        "server: {vendor}, screen {}x{}, root 0x{root:x}",
        s.width_in_pixels, s.height_in_pixels
    );
    let net_wm_name = conn.intern_atom(false, b"_NET_WM_NAME")?.reply()?.atom;
    let net_wm_pid = conn.intern_atom(false, b"_NET_WM_PID")?.reply()?.atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let focus = conn.get_input_focus()?.reply()?.focus;
    let tree = conn.query_tree(root)?.reply()?;
    println!("{} windows (bottom to top):", tree.children.len());
    for window in tree.children {
        let geo = conn.get_geometry(window)?.reply()?;
        let attrs = conn.get_window_attributes(window)?.reply()?;
        let name = conn
            .get_property(false, window, net_wm_name, utf8, 0, 1024)?
            .reply()?;
        let class = conn
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
            .reply()?;
        let pid = conn
            .get_property(false, window, net_wm_pid, AtomEnum::CARDINAL, 0, 1)?
            .reply()?
            .value32()
            .and_then(|mut v| v.next())
            .unwrap_or(0);
        let class = String::from_utf8_lossy(&class.value).replace('\0', " ");
        println!(
            "  0x{window:x} {:>5},{:<5} {:>4}x{:<4} {:<8} pid {pid:<6} class [{}] title {} chars{}",
            geo.x,
            geo.y,
            geo.width,
            geo.height,
            format!("{:?}", attrs.map_state),
            class.trim(),
            String::from_utf8_lossy(&name.value).chars().count(),
            if window == focus { "  <- focus" } else { "" },
        );
    }
    Ok(())
}
