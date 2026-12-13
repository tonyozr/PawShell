//! Prints the app list the Apps window shows (`--tree`: the menu tree).
fn print(entries: &[paw_core::AppEntry], depth: usize) {
    for e in entries {
        println!("{}{}  [{}]", "  ".repeat(depth), e.name, e.target.display());
        print(&e.children, depth + 1);
    }
}
fn main() {
    if std::env::args().any(|a| a == "--tree") {
        print(&paw_win32::apps::installed(), 0);
    } else {
        let t = std::time::Instant::now();
        let apps = paw_win32::apps::launchable();
        print(&apps, 0);
        eprintln!("{} apps in {:?}", apps.len(), t.elapsed());
    }
}
