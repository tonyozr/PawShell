//! `--example launch -- <command> [args...]`: prints what launching says.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!("{:?}", paw_win32::system::launch(&args[0], &args[1..]));
}
