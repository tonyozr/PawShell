//! Prints the virtual desktops and what the tracker tells of windows as they
//! are switched. With a number, switches to that one first; with the
//! shell's process id after it, gives the focus on as the shell does.

#[cfg(windows)]
fn main() {
    let show = || println!("{:?}", paw_win32::desktops::read());
    show();
    let (tx, rx) = async_channel::unbounded();
    let _backend = paw_win32::start(tx, Vec::new()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    if let Some(to) = std::env::args().nth(1).and_then(|a| a.parse().ok()) {
        println!("--- to {to}");
        paw_win32::desktops::switch_to(to);
        if let Some(shell) = std::env::args().nth(2).and_then(|a| a.parse().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(500));
            paw_win32::hand_focus_on(shell);
        }
    }
    let started = std::time::Instant::now();
    while started.elapsed().as_secs() < 2 {
        match rx.try_recv() {
            Ok(paw_core::ShellEvent::WindowUpserted(w)) => println!(
                "{:>5} ms  {} {}{}{}",
                started.elapsed().as_millis(),
                w.id,
                w.app_name,
                if w.elsewhere { " elsewhere" } else { "" },
                if w.minimized { " minimized" } else { "" },
            ),
            Ok(event) => println!("{:>5} ms  {event:?}", started.elapsed().as_millis()),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    show();
}

#[cfg(not(windows))]
fn main() {}
