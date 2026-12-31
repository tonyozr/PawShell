//! Prints what the activity monitor is told, for as many seconds as said
//! (30): `activity [seconds]`. Beside a running shell too.
use std::time::{Duration, Instant};

fn main() {
    env_logger::init();
    let seconds = std::env::args().nth(1).and_then(|s| s.parse().ok());
    let end = Instant::now() + Duration::from_secs(seconds.unwrap_or(30));
    let reports = paw_core::activity::listen();
    let _keys = paw_win32::win_key::watch(|_| {});
    paw_win32::activity::start();
    println!("watching");
    while Instant::now() < end {
        while let Ok(report) = reports.try_recv() {
            println!("{report:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
