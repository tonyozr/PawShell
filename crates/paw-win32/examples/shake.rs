//! Tries shake to find the pointer without the shell: a window with one of
//! the system's cursors, and the pointer shaken over it by the program.
//!
//! `shake <arrow|beam|hand|busy|size|none> <dir> [kill]`: writes pictures of the
//! screen around the pointer to `dir` and prints what happened when. With
//! `kill` the process ends in the middle, as if the shell died.

#[cfg(windows)]
fn main() {
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::w;

    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let id = match args[0].as_str() {
        "beam" => Some(IDC_IBEAM),
        "hand" => Some(IDC_HAND),
        "busy" => Some(IDC_WAIT),
        "size" => Some(IDC_SIZENWSE),
        "none" => None,
        _ => Some(IDC_ARROW),
    };
    let dir = std::path::PathBuf::from(&args[1]);
    let kill = args.get(2).is_some_and(|a| a == "kill");
    unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // `none`: the program hides the cursor over its window.
        if m == WM_SETCURSOR && std::env::args().nth(1).is_some_and(|a| a == "none") {
            unsafe { SetCursor(None) };
            return LRESULT(1);
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            lpszClassName: w!("PawShakeTrial"),
            hbrBackground: HBRUSH(GetStockObject(LTGRAY_BRUSH).0),
            hCursor: id.map_or(HCURSOR::default(), |id| LoadCursorW(None, id).unwrap()),
            ..Default::default()
        });
        let (w, h) = (1100, 800);
        let (x, y) = (
            (GetSystemMetrics(SM_CXSCREEN) - w) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - h) / 2,
        );
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("PawShakeTrial"),
            w!(""),
            WS_POPUP | WS_VISIBLE,
            x,
            y,
            w,
            h,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mut before = POINT::default();
        let _ = GetCursorPos(&mut before);
        println!("dpi {}", windows::Win32::UI::HiDpi::GetDpiForWindow(window));
        paw_win32::pointer::set_shake_to_find(true);
        let start = Instant::now();
        let mut shots = vec![200u64, 500, 700, 900, 1100, 1500, 2200];
        shots.reverse();
        let mut seen = None;
        loop {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
            let ms = start.elapsed().as_millis() as u64;
            // Rests, is shaken 1.1 s, rests.
            let t = ms.saturating_sub(100).min(1100) as f32 / 1000.;
            let dx = (t * 7. * std::f32::consts::PI).sin() * 160.;
            if ms < 1250 {
                let _ = SetCursorPos(x + w / 2 + dx as i32, y + h / 3);
            }
            let overlay = FindWindowW(w!("PawShellPointer"), None).ok();
            let visible = overlay.is_some_and(|o| IsWindowVisible(o).as_bool());
            let mut info = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetCursorInfo(&mut info);
            let state = (visible, info.flags.0, info.hCursor.is_invalid());
            if seen != Some(state) {
                println!(
                    "{ms} ms: grown one shown {visible}, cursor flags {}, null {}",
                    state.1, state.2
                );
                seen = Some(state);
            }
            if let Some(due) = shots.pop_if(|due| ms >= *due) {
                shot(&dir.join(format!("{}-{}.png", args[0], due)), x, y, w, h);
            }
            if kill && ms > 900 {
                println!("killed, grown one shown {visible}");
                let me = windows::Win32::System::Threading::GetCurrentProcess();
                let _ = windows::Win32::System::Threading::TerminateProcess(me, 1);
            }
            if ms > 2400 {
                break;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
        paw_win32::pointer::restore();
        let _ = SetCursorPos(before.x, before.y);
    }

    unsafe fn shot(path: &std::path::Path, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, w, h);
            let old = SelectObject(dc, bitmap.into());
            let _ = BitBlt(dc, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
            let mut info = BITMAPINFO::default();
            info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut px = vec![0u8; (w * h * 4) as usize];
            GetDIBits(
                dc,
                bitmap,
                0,
                h as u32,
                Some(px.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            for p in px.as_chunks_mut::<4>().0 {
                p.swap(0, 2);
                p[3] = 255;
            }
            image::save_buffer(path, &px, w as u32, h as u32, image::ColorType::Rgba8).unwrap();
        }
    }
}

#[cfg(not(windows))]
fn main() {}
