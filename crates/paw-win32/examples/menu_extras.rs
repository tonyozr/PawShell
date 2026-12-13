//! Prints what the shell's added menus would get for the visible windows
//! of a process: `menu_extras chrome.exe`.
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, PWSTR};

fn exe_of(hwnd: HWND) -> Option<std::path::PathBuf> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]).into())
    }
}

fn main() {
    let wanted = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "chrome.exe".into())
        .to_lowercase();
    let mut found: Vec<HWND> = Vec::new();
    unsafe extern "system" fn each(hwnd: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HWND>) };
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            list.push(hwnd);
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    for hwnd in found {
        let Some(exe) = exe_of(hwnd) else { continue };
        if !exe
            .file_name()
            .is_some_and(|n| n.to_string_lossy().to_lowercase() == wanted)
        {
            continue;
        }
        let mut title = [0u16; 256];
        let n = unsafe { GetWindowTextW(hwnd, &mut title) };
        if n == 0 {
            continue;
        }
        println!(
            "window {:?}",
            String::from_utf16_lossy(&title[..n as usize])
                .chars()
                .count()
        );
        let extras = paw_win32::menu_extras::extras(hwnd, Some(&exe));
        let labels = |items: &[paw_core::MenuItem]| {
            items.iter().map(|i| i.label.clone()).collect::<Vec<_>>()
        };
        println!("  window commands: {:?}", labels(&extras.window_commands));
        println!("  tasks: {:?}", labels(&extras.tasks));
        println!("  recent categories: {:?}", labels(&extras.recent));
        println!(
            "  info: {:?} {:?} {:?}",
            extras.info.description, extras.info.version, extras.info.publisher
        );
        break;
    }
}
