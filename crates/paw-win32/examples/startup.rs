//! Lists what pawsession would start at sign-in, without starting it.
//! `--example startup -- <text>` starts the Store apps' tasks named so.
fn main() {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();
    if let Some(wanted) = std::env::args().nth(1) {
        for item in paw_win32::startup::items() {
            if let paw_win32::startup::Action::Package { app, program } = &item.action
                && item.name.contains(&wanted)
            {
                paw_win32::startup::start_package(app, program.as_ref());
            }
        }
        return;
    }
    for item in paw_win32::startup::items() {
        let what = match &item.action {
            paw_win32::startup::Action::Command(c) => format!("run  {c}"),
            paw_win32::startup::Action::Open(p) => format!("open {}", p.display()),
            paw_win32::startup::Action::Once { command, .. } => format!("once {command}"),
            paw_win32::startup::Action::Package { app, program } => match program {
                Some(p) => format!("app  {app}: {} {}", p.executable, p.parameters),
                None => format!("app  {app}"),
            },
        };
        let mark = if item.disabled { "off" } else { "on " };
        println!("[{mark}] {:<30} {what}", item.name);
    }
}
