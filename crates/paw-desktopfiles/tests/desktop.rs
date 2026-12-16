use std::{
    io::{BufRead, BufReader},
    process::{Command, Stdio},
};

#[test]
fn publishes_disks_without_mapping_and_exits_with_parent() {
    let server = paw_xserver::start(paw_xserver::native::none()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_paw-desktopfiles"))
        .args(["files", "folders"])
        .env("DISPLAY", &server.env)
        .env("XAUTHORITY", &server.xauthority)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let names: Vec<_> = line
        .split_whitespace()
        .map(|id| server.toplevel(id.parse().unwrap()).unwrap().title)
        .collect();
    assert!(names.iter().any(|n| n.starts_with("local\n")));
    assert!(
        !names
            .iter()
            .any(|n| n.starts_with("files\n") || n.starts_with("folders\n"))
    );
    assert!(server.desktop_windows().is_empty());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}
