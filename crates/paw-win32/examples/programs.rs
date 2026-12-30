//! Tells which of the given programs run, windows or not:
//! `cargo run -p paw-win32 --example programs -- C:\path\app.exe`.
//! An Apps folder entry (`shell:AppsFolder\…`) will do, too.
//! `--quit` first quits the ones that run.
use std::path::{Path, PathBuf};

fn main() {
    let _com = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        )
    };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let quit = args.iter().any(|a| a == "--quit");
    args.retain(|a| a != "--quit");
    let programs: Vec<PathBuf> = args
        .iter()
        .map(|a| paw_win32::apps::executable_of(Path::new(a)).unwrap_or_else(|| a.into()))
        .map(|p: PathBuf| paw_win32::programs::started_by(&p).unwrap_or(p))
        .collect();
    let started = std::time::Instant::now();
    let running = paw_win32::programs::running(&programs);
    println!("looked in {:?}", started.elapsed());
    for (i, program) in programs.iter().enumerate() {
        let runs = running.contains(&i);
        let tells = paw_win32::programs::tells(program);
        println!("{}: runs {runs}, tells {tells}", program.display());
        if quit && runs && tells {
            paw_win32::programs::quit(program, false);
            let left = paw_win32::programs::running(std::slice::from_ref(program));
            println!("  quit; still runs: {}", !left.is_empty());
        }
    }
}
