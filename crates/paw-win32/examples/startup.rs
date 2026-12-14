//! Lists what pawsession would start at sign-in, without starting it.
fn main() {
    for item in paw_win32::startup::items() {
        let what = match &item.action {
            paw_win32::startup::Action::Command(c) => format!("run  {c}"),
            paw_win32::startup::Action::Open(p) => format!("open {}", p.display()),
            paw_win32::startup::Action::Once { command, .. } => format!("once {command}"),
            paw_win32::startup::Action::Package(app) => format!("app  {app}"),
        };
        let mark = if item.disabled { "off" } else { "on " };
        println!("[{mark}] {:<30} {what}", item.name);
    }
}
