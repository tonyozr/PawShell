//! Saves the shell's icon of a file at a size as PNG, and prints how much
//! of it is covered: `icon_dump <path> <size> <out.png>`.
fn main() {
    let mut a = std::env::args().skip(1);
    let path = a.next().unwrap();
    let size: u32 = a.next().unwrap().parse().unwrap();
    let out = a.next().unwrap();
    let icon = paw_win32::file_icon(std::path::Path::new(&path), size).expect("icon");
    let mut px = icon.bgra.clone();
    for p in px.chunks_mut(4) {
        p.swap(0, 2);
    }
    let img = image::RgbaImage::from_raw(icon.width, icon.height, px).unwrap();
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p.0[3] > 16 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    println!(
        "{}x{} opaque bbox {x0},{y0}..{x1},{y1}",
        icon.width, icon.height
    );
    for y in [0u32, 1, 2, 3, icon.height / 2] {
        let row: Vec<String> = (0..8)
            .map(|x| format!("{:?}", img.get_pixel(x, y).0))
            .collect();
        println!("row {y}: {}", row.join(" "));
    }
    img.save(out).unwrap();
}
