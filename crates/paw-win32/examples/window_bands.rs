//! Checks that the band redirection finds the immersive shell's imports,
//! and that this process is refused bands.
use windows::Win32::Foundation::GetLastError;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{s, w};

type CreateWindowInBand = unsafe extern "system" fn(
    u32,
    *const u16,
    *const u16,
    u32,
    i32,
    i32,
    i32,
    i32,
    usize,
    usize,
    usize,
    usize,
    u32,
) -> usize;

fn main() {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();
    unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll")).unwrap();
        let f: CreateWindowInBand =
            std::mem::transmute(GetProcAddress(user32, s!("CreateWindowInBand")).unwrap());
        for band in [1, 2, 7, 16] {
            let hwnd = f(
                0,
                w!("STATIC").0,
                std::ptr::null(),
                0,
                0,
                0,
                1,
                1,
                0,
                0,
                0,
                0,
                band,
            );
            println!("band {band}: hwnd {hwnd:#x}, error {:?}", GetLastError());
        }
    }
    println!(
        "redirected: {}",
        paw_win32::immersive::redirect_window_bands()
    );
}
