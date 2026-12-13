//! The session: lock, sign out, restart, shut down, through logind
//! (`loginctl`, `systemctl`), which lets the active local user do them.

use std::process::Command;

fn run(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let status = Command::new(program).args(args).status()?;
    anyhow::ensure!(status.success(), "{program} {}: {status}", args.join(" "));
    Ok(())
}

/// Locks the screen: a screen locker found on `PATH`, else logind, which
/// asks whatever locker listens to the session (`xss-lock`).
pub fn lock() -> anyhow::Result<()> {
    for (program, args) in [
        ("xsecurelock", &[][..]),
        ("i3lock", &["-c", "202020"][..]),
        ("slock", &[][..]),
        ("xlock", &[][..]),
    ] {
        if crate::on_path(program) {
            return crate::spawn(Command::new(program).args(args)).map_err(Into::into);
        }
    }
    run("loginctl", &["lock-session"])
}

/// Ends the session. The session script (`pawshell-session`) ends with
/// PawShell; logind is asked too, so that anything left behind goes.
pub fn sign_out() -> anyhow::Result<()> {
    match std::env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() => run("loginctl", &["terminate-session", &id]),
        _ => Ok(()),
    }
}

pub fn restart() -> anyhow::Result<()> {
    run("systemctl", &["reboot"])
}

pub fn shut_down() -> anyhow::Result<()> {
    run("systemctl", &["poweroff"])
}
