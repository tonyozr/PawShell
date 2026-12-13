//! Lists a process's visible windows, or saves one of them (drawn by
//! itself, through PrintWindow: nothing else on screen) as a PNG:
//! `own_window_shot <pid>` / `own_window_shot <pid> <hwnd> <out.png>`.
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(window: HWND, dc: HDC, flags: u32) -> BOOL;
}

fn main() {
    let mut args = std::env::args().skip(1);
    let pid: u32 = args.next().expect("pid").parse().unwrap();
    match args.next() {
        None => unsafe {
            unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
                unsafe {
                    let mut p = 0;
                    GetWindowThreadProcessId(h, Some(&mut p));
                    if p == l.0 as u32 && IsWindowVisible(h).as_bool() {
                        let mut r = RECT::default();
                        let _ = GetWindowRect(h, &mut r);
                        println!(
                            "{} {},{} {}x{}",
                            h.0 as isize,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top
                        );
                    }
                }
                true.into()
            }
            let _ = EnumWindows(Some(each), LPARAM(pid as isize));
        },
        Some(hwnd) => unsafe {
            let h = HWND(hwnd.parse::<isize>().unwrap() as *mut _);
            let out = args.next().expect("out");
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let (w, hgt) = (r.right - r.left, r.bottom - r.top);
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, w, hgt);
            let old = SelectObject(mem, bmp.into());
            let _ = PrintWindow(h, mem, 2);
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -hgt,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut px = vec![0u8; (w * hgt * 4) as usize];
            GetDIBits(
                mem,
                bmp,
                0,
                hgt as u32,
                Some(px.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            for p in px.chunks_mut(4) {
                p.swap(0, 2);
                p[3] = 255;
            }
            image::RgbaImage::from_raw(w as u32, hgt as u32, px)
                .unwrap()
                .save(out)
                .unwrap();
        },
    }
}
