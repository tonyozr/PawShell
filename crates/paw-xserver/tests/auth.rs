//! Clients without the server's cookie are refused at setup.

use std::io::{Read, Write};
use std::net::TcpStream;

fn setup_reply(name: &[u8], data: &[u8]) -> u8 {
    let server = paw_xserver::start(paw_xserver::native::none()).expect("server");
    let port: u16 = server.env.rsplit(':').next().unwrap().parse().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", 6000 + port)).expect("connect");
    let pad = |n: usize| (4 - n % 4) % 4;
    let mut request = vec![b'l', 0, 11, 0, 0, 0];
    request.extend((name.len() as u16).to_le_bytes());
    request.extend((data.len() as u16).to_le_bytes());
    request.extend([0, 0]);
    request.extend(name);
    request.extend(vec![0; pad(name.len())]);
    request.extend(data);
    request.extend(vec![0; pad(data.len())]);
    stream.write_all(&request).unwrap();
    let mut status = [0u8; 1];
    stream.read_exact(&mut status).unwrap();
    status[0]
}

#[test]
fn no_cookie_and_wrong_cookie_are_refused() {
    assert_eq!(setup_reply(b"", b""), 0);
    assert_eq!(setup_reply(b"MIT-MAGIC-COOKIE-1", &[0; 16]), 0);
}
