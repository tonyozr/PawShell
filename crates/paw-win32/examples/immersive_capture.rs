//! Checks that immersive::start's debug capture logs the system's failure
//! messages (outside shell mode, Start fails with RPC_E_WRONG_THREAD).
fn main() {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .init();
    paw_win32::immersive::start(std::env::temp_dir());
    std::thread::sleep(std::time::Duration::from_secs(5));
}
