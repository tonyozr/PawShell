//! Prints the desktop background, the displays and the look, then reports
//! changes for a couple of seconds.
fn main() {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();
    println!("{:?}", paw_win32::wallpaper::current());
    for (id, rect) in paw_win32::wallpaper::monitors() {
        println!(
            "{id} {rect:?} -> {:?}",
            paw_win32::wallpaper::current_for(Some(&id)).image
        );
    }
    println!("{:?}", paw_win32::appearance::current_appearance());
    paw_win32::appearance::watch(|w, a| println!("changed: {w:?} {a:?}"));
    std::thread::sleep(std::time::Duration::from_secs(2));
}
