//! A client hears that the server is gone, also when a program the
//! server's process started lives on: that program must not hold the
//! client's connection open.
//!
//! The test runs itself three times: as the client (the test proper), as
//! the server's process, and as the program that outlives it.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;

const ROLE: &str = "PAW_X_GONE_ROLE";
const TEST: &str = "a_client_hears_the_server_go_though_its_child_lives_on";

fn again(role: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("test program"));
    command
        .args(["--exact", TEST, "--nocapture"])
        .env(ROLE, role)
        .stdin(Stdio::piped());
    command
}

/// The server's process: serves, starts a program once a client is
/// connected, and ends.
fn server() -> ! {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    println!("display={}", server.env);
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    let child = again("outliving")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("child");
    // Its input closes when this process ends.
    std::mem::forget(child);
    std::process::exit(0);
}

/// Lives a while longer than the process that started it.
fn outliving() -> ! {
    let mut rest = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut rest);
    std::thread::sleep(Duration::from_secs(4));
    std::process::exit(0);
}

#[test]
fn a_client_hears_the_server_go_though_its_child_lives_on() {
    match std::env::var(ROLE).as_deref() {
        Ok("server") => server(),
        Ok("outliving") => outliving(),
        _ => {}
    }
    let mut process = again("server")
        .stdout(Stdio::piped())
        .spawn()
        .expect("server process");
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    let display = lines
        .by_ref()
        .map_while(Result::ok)
        .find_map(|line| line.strip_prefix("display=").map(str::to_string))
        .expect("the server's display");
    let number: u16 = display.rsplit(':').next().unwrap().parse().unwrap();

    let mut client = TcpStream::connect(("127.0.0.1", 6000 + number)).expect("connect");
    // The start of a setup request: the server waits for the rest.
    client.write_all(&[b'l', 0, 11, 0]).unwrap();
    std::thread::sleep(Duration::from_millis(500));

    process.stdin.take().unwrap().write_all(b"go\n").unwrap();
    process.wait().expect("server process ends");

    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut byte = [0u8; 1];
    match client.read(&mut byte) {
        Ok(0) => {}
        Ok(_) => panic!("the server answered half a setup request"),
        Err(err) => assert!(
            !matches!(
                err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ),
            "the connection is still open after the server ended: {err}"
        ),
    }
}
