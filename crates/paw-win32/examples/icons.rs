//! Checks the "larger icon from the resource" trick on the small icons of
//! open windows (the same kind of HICON apps give the notification area):
//! `cargo run -p paw-win32 --example icons -- out.ppm`.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

fn main() {
    let mut windows: Vec<HWND> = Vec::new();
    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            list.push(hwnd);
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut windows as *mut _ as isize));
    }
    let mut seen = std::collections::HashSet::new();
    for hwnd in windows {
        let mut icon = 0usize;
        unsafe {
            let mut out = 0usize;
            if SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                200,
                Some(&mut out),
            )
            .0 != 0
            {
                icon = out;
            }
            if icon == 0 {
                icon = GetClassLongPtrW(hwnd, GCLP_HICONSM);
            }
        }
        if icon == 0 || !seen.insert(icon) {
            continue;
        }
        let mut title = [0u16; 80];
        let n = unsafe { GetWindowTextW(hwnd, &mut title) };
        let title = String::from_utf16_lossy(&title[..n as usize]);
        let (small, big) = paw_win32::probe_icon(icon as isize, 32);
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let exe = paw_win32::process_image_path(pid);
        let difference = small
            .as_ref()
            .zip(exe.as_ref())
            .and_then(|(small, exe)| paw_win32::probe_difference(small, exe));
        println!(
            "{:<40} handle {:>9} resource {:>7} exe difference {}",
            title.chars().take(40).collect::<String>(),
            small
                .map(|i| format!("{}x{}", i.width, i.height))
                .unwrap_or("-".into()),
            big.map(|i| format!("{}x{}", i.width, i.height))
                .unwrap_or("-".into()),
            difference.map(|d| format!("{d:.3}")).unwrap_or("-".into()),
        );
    }
}
