//! The environment of the apps and widgets the shell starts, where it
//! differs from the shell's own: with PawShell's X server in front of a
//! display that was there already, the shell stays on that display and
//! what it starts gets the server's `DISPLAY` and `XAUTHORITY`: apps and
//! widgets (`x11.server = "on"`), or widgets only (`"widgets"`). Widgets
//! here include the tray apps Control Center keeps running.

use std::ffi::OsString;
use std::process::Command;
use std::sync::OnceLock;

static APP_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();
static WIDGET_ENV: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();

/// Sets what [`app_env`] gives apps; once, at start.
pub fn set_app_env(vars: Vec<(OsString, OsString)>) {
    let _ = APP_ENV.set(vars);
}

/// Sets what [`widget_env`] gives widgets; once, at start.
pub fn set_widget_env(vars: Vec<(OsString, OsString)>) {
    let _ = WIDGET_ENV.set(vars);
}

/// Gives an app about to be started the environment apps get.
pub fn app_env(command: &mut Command) -> &mut Command {
    with(&APP_ENV, command)
}

/// Gives a widget's program about to be started the environment widgets
/// get.
pub fn widget_env(command: &mut Command) -> &mut Command {
    with(&WIDGET_ENV, command)
}

fn with<'a>(
    env: &OnceLock<Vec<(OsString, OsString)>>,
    command: &'a mut Command,
) -> &'a mut Command {
    if let Some(vars) = env.get() {
        command.envs(vars.iter().map(|(k, v)| (k, v)));
    }
    command
}
