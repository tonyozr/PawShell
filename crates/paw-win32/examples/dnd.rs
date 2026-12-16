//! Probe Quiet Hours / Do Not Disturb: `cargo run -p paw-win32 --example dnd`
//! Optional: `on` / `off` to set it.

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    match std::env::args().nth(1).as_deref() {
        Some("on") => {
            println!("set on: {}", paw_win32::dnd::set(true));
        }
        Some("off") => {
            println!("set off: {}", paw_win32::dnd::set(false));
        }
        _ => {}
    }
    match paw_win32::dnd::is_on() {
        Some(on) => println!("is_on: {on}"),
        None => println!("is_on: unavailable"),
    }
}
