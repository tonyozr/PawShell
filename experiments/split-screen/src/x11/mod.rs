//! X11: the areas are monitors of RandR 1.5, which the X server keeps by
//! itself. Nothing is copied and no rights are needed. A monitor of RandR is
//! what window managers and programs go by; the output (`xrandr`) stays one.
//!
//! Without arguments: the editor. `--session` holds a split: it fits the
//! areas when the panel's mode changes, and ends the split at
//! Ctrl+Alt+Shift+F12. The editor starts it; with a layout after it
//! (`x,y,w,h;…`, from the panel's corner) it makes the split first.
//! In PawShell's Wayland session the compositor makes the monitors and
//! keeps them (`pawland`); only the editor's window is an X one there.
//!
//! With `--only` the editor only tells what was cut. `--clean` ends all
//! splits.

mod canvas;
mod editor;
mod monitors;
mod pawland;
mod session;

use std::process::{Command, ExitCode, Stdio};

use anyhow::{Context, Result};
use monitors::Display;

fn run(args: &[String]) -> Result<()> {
    let has = |a: &str| args.iter().any(|b| b == a);
    if let Some(compositor) = pawland::Compositor::connect()? {
        return pawland::run(compositor, args);
    }
    let display = Display::open()?;
    if has("--clean") {
        return display.end_all();
    }
    if let Some(at) = args.iter().position(|a| a == "--session") {
        if let Some(text) = args.get(at + 1) {
            let mut panel = display.panel_with_pointer()?;
            let size = (panel.rect.w, panel.rect.h);
            let layout = crate::layout::Layout::parse(text, size)
                .context("This is not a way to split the screen.")?;
            display.split(&mut panel, &layout.areas)?;
        }
        return session::hold(&display);
    }
    editor::run(&display, has("--only"))
}

/// Starts the holder of the splits, which takes over from the one there is.
fn start_session() -> Result<()> {
    use std::os::unix::process::CommandExt;
    // Its own group: it outlives the shell that started the editor.
    Command::new(std::env::current_exe()?)
        .arg("--session")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .context("The split is not held")?;
    Ok(())
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Err(e) = run(&args) else {
        return ExitCode::SUCCESS;
    };
    eprintln!("{e:#}");
    // From the paw menu nobody sees that.
    if args.is_empty() {
        tell(&format!("{e:#}"));
    }
    ExitCode::FAILURE
}

/// A notification: what is started from the paw menu has no terminal.
fn tell(text: &str) {
    _ = Command::new("notify-send")
        .args(["--app-name=Split Screen", "Split Screen", text])
        .status();
}
