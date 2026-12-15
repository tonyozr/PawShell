//! PawShell's own widgets: dockapps (X11), shown by PawShell on its
//! desktop and by any dock that takes dockapps (Window Maker, Fluxbox's
//! slit). `paw-widgets <name>`; `paw-widgets --list` lists them.
//!
//! Modern ones redraw at any size the shell gives them (`_PAW_WIDGET`);
//! old-school ones are 64×64 pictures, as dockapps always were.

mod classic;
mod dockapp;
mod modern;
mod pixels;
mod stats;

use paw_core::widgets::BUILT_IN;

fn main() {
    let name = std::env::args().nth(1).unwrap_or_default();
    let result = match name.as_str() {
        "clock" => dockapp::run(modern::Clock),
        "calendar" => dockapp::run(modern::Calendar::default()),
        "system" => dockapp::run(modern::System::default()),
        "lcdclock" => dockapp::run(classic::LcdClock),
        "load" => dockapp::run(classic::Load::default()),
        "hello" => dockapp::run(classic::Hello::default()),
        "--list" => {
            for w in BUILT_IN {
                println!("{}\t{}\t{}", w.name, w.title, w.about);
            }
            return;
        }
        _ => {
            eprintln!("usage: paw-widgets <widget>   (paw-widgets --list)");
            std::process::exit(2);
        }
    };
    if let Err(err) = result {
        // The shell (or the X server) going away ends a widget: not an error.
        let gone = err.to_string().contains("closed the connection");
        if !gone {
            eprintln!("paw-widgets {name}: {err}");
            std::process::exit(1);
        }
    }
}
