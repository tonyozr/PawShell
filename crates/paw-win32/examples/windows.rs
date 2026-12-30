//! Prints the windows the Win32 backend tracks, with their global menus.
//! `cargo run -p paw-win32 --example windows`

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use paw_core::{ShellEvent, WindowBackend};

    let (tx, rx) = async_channel::unbounded();
    let backend = paw_win32::start(tx, Vec::new())?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    while let Ok(event) = rx.try_recv() {
        match event {
            ShellEvent::WindowUpserted(w) => {
                let menu = backend.menu_titles(w.id);
                println!(
                    "{:<14} {:<28} {:?} {}{}",
                    w.id.to_string(),
                    w.app_name,
                    w.title.chars().take(50).collect::<String>(),
                    w.app.0,
                    if menu.is_empty() {
                        String::new()
                    } else {
                        format!("  menu: {menu:?}")
                    }
                );
                if !menu.is_empty() {
                    let found = backend.menu_search(w.id);
                    println!("    {} searchable commands, e.g.:", found.len());
                    for entry in found.iter().take(4) {
                        println!(
                            "      {} ▸ {}  {}",
                            entry.path.join(" ▸ "),
                            entry.label,
                            entry.shortcut.clone().unwrap_or_default()
                        );
                    }
                }
            }
            ShellEvent::ActiveChanged { window, .. } => println!("active: {window:?}"),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
