//! Prints what apps offer to do from their dock icons: `tasks <program or
//! Apps folder entry>...`. With `--run <title>` first, does the one so named.
use std::path::Path;
use std::time::Instant;

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut wanted = None;
    if args.len() > 2 && args[0] == "--run" {
        wanted = Some(args.remove(1));
        args.remove(0);
    }
    for target in args {
        let began = Instant::now();
        let tasks = paw_win32::menu_extras::tasks(None, Some(Path::new(&target)));
        println!("{target} ({:?})", began.elapsed());
        for task in tasks {
            println!("    {task:?}");
            if wanted.as_ref() == Some(&task.title) {
                paw_win32::menu_extras::run(&task);
            }
        }
    }
}
