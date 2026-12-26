//! `serve [seconds]`: registers the shell window as the desktop, as PawShell
//! does as the shell. `run <program> [arguments]`: starts a program through
//! whichever shell has the desktop registered.
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("serve") => {
            let seconds = args.get(1).map_or(Ok(20), |s| s.parse())?;
            paw_win32::shell_windows::start(unsafe { GetShellWindow() }.0 as isize);
            std::thread::sleep(std::time::Duration::from_secs(seconds));
        }
        Some("run") if args.len() > 1 => {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
            paw_win32::shell_windows::execute_through_shell(&args[1], &args[2..].join(" "))?;
            println!("started");
        }
        _ => anyhow::bail!("serve [seconds] | run <program> [arguments]"),
    }
    Ok(())
}
