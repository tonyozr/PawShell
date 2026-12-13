//! Reads Control Center state repeatedly (as the shell's poll does).
fn main() {
    for i in 0..8 {
        let t = std::time::Instant::now();
        let s = paw_win32::controls::state();
        println!(
            "{i}: wifi {:?} bt {:?} net {:?} ({:?})",
            s.wifi,
            s.bluetooth,
            s.network.is_some(),
            t.elapsed()
        );
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}
