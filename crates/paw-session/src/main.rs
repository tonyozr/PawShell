//! `pawsession`: the program Winlogon starts instead of `explorer.exe`.
//!
//! It shows a short session chooser (PawShell, Windows Explorer, sign out)
//! with a countdown to the default, starts the chosen session, and stays in
//! the background: when PawShell quits, the chooser comes back, like a
//! display manager on Unix.
//!
//! ```text
//! pawsession --install     make it this user's shell (no admin needed)
//! pawsession --uninstall   back to Explorer
//! pawsession --preview     show the chooser without starting anything
//! ```
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod chooser;

/// Opens `%LOCALAPPDATA%\PawShell\<name>` for writing, keeping the
/// previous one as `<name>.old` (handy after a crash).
#[cfg(windows)]
pub(crate) fn log_file(name: &str) -> Option<std::fs::File> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("PawShell");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(name);
    let _ = std::fs::rename(&path, dir.join(format!("{name}.old")));
    std::fs::File::create(path).ok()
}

#[cfg(windows)]
fn main() {
    let arg = std::env::args().nth(1);
    // The session runs once per sign-in. Checked before anything else, so a
    // second copy does not even rotate the log of the first.
    let _instance = if arg.is_none() {
        match paw_win32::instance::acquire("Session", std::time::Duration::ZERO) {
            Some(instance) => Some(instance),
            None => return,
        }
    } else {
        None
    };
    // Winlogon starts us in System32; what we start (startup programs,
    // PawShell) begins in the user's folder.
    let _ = std::env::set_current_dir(paw_win32::system::home());
    if arg.is_none() {
        clear_old_copies();
    }
    let mut logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    // As the session, nobody sees stderr: log to a file.
    if arg.is_none()
        && let Some(file) = log_file("session.log")
    {
        logger.target(env_logger::Target::Pipe(Box::new(file)));
    }
    logger.init();
    paw_ui::crash::install("pawsession");
    match arg.as_deref() {
        Some("--install") => exit_with(install()),
        Some("--uninstall") => exit_with(paw_win32::session::uninstall().map(|()| {
            println!("Explorer is this user's shell again (takes effect at next sign-in).")
        })),
        Some("--preview") => chooser::run(true),
        None => chooser::run(false),
        Some(other) => {
            eprintln!("unknown argument {other}; use --install, --uninstall or --preview");
            std::process::exit(2);
        }
    }
}

/// Programs an update moved aside while they ran (`pawshell.exe.old-1`):
/// deleted once nothing runs them.
#[cfg(windows)]
fn clear_old_copies() {
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.to_path_buf()))
    else {
        return;
    };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().contains(".old-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(windows)]
fn install() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?;
    let shell = exe.with_file_name("pawshell.exe");
    anyhow::ensure!(
        shell.exists(),
        "{} not found next to pawsession.exe",
        shell.display()
    );
    paw_win32::session::install(&exe)?;
    println!(
        "pawsession is now this user's shell (takes effect at next sign-in).\n\
         To undo: pawsession --uninstall"
    );
    Ok(())
}

#[cfg(windows)]
fn exit_with(result: anyhow::Result<()>) {
    if let Err(err) = result {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "pawsession is for Windows. On Unix-likes, pick PawShell in your display \
         manager's session list (see packaging/xsessions/pawshell.desktop)."
    );
}
