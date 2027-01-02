//! The session: lock, sleep, sign out, restart, shut down. With systemd, through
//! logind (`loginctl`, `systemctl`), which lets the active local user do
//! them. Without it (FreeBSD, Linux without systemd), through ConsoleKit2
//! on the system bus, which asks polkit as logind does; failing that,
//! shutdown(8), which FreeBSD lets members of the `operator` group run.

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
    anyhow::ensure!(
        crate::on_path("loginctl"),
        "no screen locker found (install xsecurelock, i3lock, slock or xlockmore)"
    );
    run("loginctl", &["lock-session"])
}

/// The same in our Wayland session, where X lockers cover nothing.
pub fn lock_wayland() -> anyhow::Result<()> {
    for (program, args) in [
        ("swaylock", &["-f", "-c", "202020"][..]),
        ("gtklock", &["-d"][..]),
        ("waylock", &["-fork-on-lock"][..]),
        ("hyprlock", &[][..]),
    ] {
        if crate::on_path(program) {
            return crate::spawn(Command::new(program).args(args)).map_err(Into::into);
        }
    }
    anyhow::bail!("no screen locker found (install swaylock, gtklock, waylock or hyprlock)")
}

/// Ends the session. The session script (`pawshell-session`) ends with
/// PawShell; logind is asked too, so that anything left behind goes.
pub fn sign_out() -> anyhow::Result<()> {
    match std::env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() && crate::on_path("loginctl") => {
            run("loginctl", &["terminate-session", &id])
        }
        _ => Ok(()),
    }
}

/// Would the system sleep if asked to? Blocks on the system bus.
pub fn can_sleep() -> bool {
    let Ok(bus) = zbus::blocking::Connection::system() else {
        return false;
    };
    let ask = |name: &str, path: &str, interface: &str| -> Option<String> {
        let reply = bus.call_method(Some(name), path, Some(interface), "CanSuspend", &());
        reply.ok()?.body().deserialize().ok()
    };
    let can = ask(
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .or_else(|| {
        ask(
            "org.freedesktop.ConsoleKit",
            "/org/freedesktop/ConsoleKit/Manager",
            "org.freedesktop.ConsoleKit.Manager",
        )
    });
    // "challenge": after a password.
    matches!(can.as_deref(), Some("yes" | "challenge"))
}

pub fn sleep() -> anyhow::Result<()> {
    if crate::on_path("systemctl") {
        return run("systemctl", &["suspend"]);
    }
    consolekit("Suspend")
}

pub fn restart() -> anyhow::Result<()> {
    power("reboot", "Reboot", &["-r", "now"])
}

pub fn shut_down() -> anyhow::Result<()> {
    // shutdown(8): FreeBSD powers off with -p; elsewhere -h halts and, as
    // a rule, powers off.
    let halt = if cfg!(target_os = "freebsd") {
        "-p"
    } else {
        "-h"
    };
    power("poweroff", "PowerOff", &[halt, "now"])
}

/// systemd's `systemctl <verb>`, else ConsoleKit2's `<method>`, else
/// `shutdown <args>`.
fn power(verb: &str, method: &str, args: &[&str]) -> anyhow::Result<()> {
    if crate::on_path("systemctl") {
        return run("systemctl", &[verb]);
    }
    match consolekit(method) {
        Ok(()) => Ok(()),
        Err(err) => {
            log::info!("ConsoleKit {method}: {err:#}; trying shutdown(8)");
            run("shutdown", args)
        }
    }
}

/// Calls a ConsoleKit2 manager method that takes `interactive` (polkit may
/// then ask for a password through the session's agent).
fn consolekit(method: &str) -> anyhow::Result<()> {
    let bus = zbus::blocking::Connection::system()?;
    bus.call_method(
        Some("org.freedesktop.ConsoleKit"),
        "/org/freedesktop/ConsoleKit/Manager",
        Some("org.freedesktop.ConsoleKit.Manager"),
        method,
        &(true,),
    )?;
    Ok(())
}
