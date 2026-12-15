//! Windows: gives pawshell.exe the paw as its icon (Explorer, the taskbar,
//! and every window GPUI opens, which takes resource 1 as its icon). Made
//! from the paw's first frame at the sizes Windows asks for.

use std::path::PathBuf;

const PAW: &str = "../paw-ui/assets/icons/paw/00.png";
const SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

fn main() {
    println!("cargo:rerun-if-changed={PAW}");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("pawshell.ico");
    std::fs::write(&ico, make_ico()).expect("writing pawshell.ico");
    let rc = out.join("pawshell.rc");
    // Resource 1: the icon GPUI loads for its windows.
    let path = ico.display().to_string().replace('\\', "/");
    std::fs::write(&rc, format!("1 ICON \"{path}\"\n")).expect("writing pawshell.rc");
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_optional()
        .expect("compiling the icon resource");
}

/// An .ico of PNG images, one per size.
fn make_ico() -> Vec<u8> {
    use image::imageops::FilterType;
    let paw = image::open(PAW).expect("reading the paw").to_rgba8();
    let images: Vec<Vec<u8>> = SIZES
        .iter()
        .map(|&size| {
            // Pixel art: blown up by repeating pixels, made smaller smoothly.
            let filter = if size >= paw.width() {
                FilterType::Nearest
            } else {
                FilterType::Lanczos3
            };
            let resized = image::imageops::resize(&paw, size, size, filter);
            let mut png = Vec::new();
            resized
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .expect("encoding png");
            png
        })
        .collect();
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0]);
    ico.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * SIZES.len() as u32;
    for (size, png) in SIZES.iter().zip(&images) {
        let side = if *size >= 256 { 0 } else { *size as u8 };
        ico.extend_from_slice(&[side, side, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for png in images {
        ico.extend_from_slice(&png);
    }
    ico
}
