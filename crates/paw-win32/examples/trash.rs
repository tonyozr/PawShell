//! Prints whether the Recycle Bin is full and saves its icon:
//! `trash <out.png>`.
fn main() {
    let full = paw_win32::trash::is_full();
    println!("full: {full:?}");
    let icon = paw_win32::trash::icon(full.unwrap_or(false), 128).expect("icon");
    let mut px = icon.bgra.clone();
    for p in px.chunks_mut(4) {
        p.swap(0, 2);
    }
    println!("{}x{}", icon.width, icon.height);
    image::RgbaImage::from_raw(icon.width, icon.height, px)
        .unwrap()
        .save(std::env::args().nth(1).unwrap())
        .unwrap();
}
