//! Prints the sound output state (read-only):
//! `cargo run -p paw-win32 --example audio`. With `--reapply`, sets the
//! current default output as default again (checks the call, changes nothing).
fn main() {
    if std::env::args().any(|a| a == "--reapply") {
        let state = paw_win32::audio::state().expect("an output");
        let current = state.outputs.iter().find(|o| o.default).expect("a default");
        println!(
            "reapply {}: {:?}",
            current.name,
            paw_win32::audio::set_default_output(&current.id)
        );
    }
    match paw_win32::audio::state() {
        Some(state) => {
            println!(
                "volume {:.0}%{}",
                state.volume * 100.,
                if state.muted { " (muted)" } else { "" }
            );
            for o in state.outputs {
                println!("{} {}", if o.default { "*" } else { " " }, o.name);
            }
        }
        None => println!("no output device"),
    }
}
