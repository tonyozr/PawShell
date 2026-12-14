//! Looks up icons the way the dock does and saves them as PNG:
//! `cargo run -p paw-freedesktop --example icon -- user-trash firefox`
//! (or the path of a `.desktop` file, or `--app <class>`).

#[cfg(not(unix))]
fn main() {
    eprintln!("freedesktop icons: run this on Linux or BSD");
}

#[cfg(unix)]
fn main() {
    let mut args = std::env::args().skip(1).peekable();
    let size = 128;
    while let Some(name) = args.next() {
        let icon_name = if name == "--app" {
            let class = args.next().unwrap_or_default();
            let entry = paw_freedesktop::apps::for_window(&class, None);
            println!(
                "{class}: {:?}",
                entry.as_ref().map(|e| (&e.id, &e.name, &e.icon))
            );
            match entry.and_then(|e| e.icon) {
                Some(icon) => icon,
                None => continue,
            }
        } else {
            name
        };
        let path = paw_freedesktop::icons::lookup(&icon_name, size);
        println!("{icon_name}: {path:?}");
        let Some(icon) = path.and_then(|p| paw_freedesktop::icons::render(&p, size)) else {
            println!("  not rendered");
            continue;
        };
        let mut rgba = icon.bgra;
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let out = std::env::temp_dir().join(format!("icon-{}.png", icon_name.replace('/', "_")));
        image::RgbaImage::from_raw(icon.width, icon.height, rgba)
            .unwrap()
            .save(&out)
            .unwrap();
        println!("  {}x{} -> {}", icon.width, icon.height, out.display());
    }
}
