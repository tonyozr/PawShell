//! `move_into <file> <folder>`: moves a file as a drop on a dock folder does.
fn main() {
    let mut args = std::env::args().skip(1);
    let file = std::path::PathBuf::from(args.next().unwrap());
    let folder = std::path::PathBuf::from(args.next().unwrap());
    paw_win32::trash::move_into(&[file], &folder);
}
