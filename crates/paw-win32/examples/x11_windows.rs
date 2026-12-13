//! Lists a process's top-level windows with their AppUserModelID (how
//! PawShell's X server names X clients' apps to the taskbar):
//! `cargo run -p paw-win32 --example x11_windows -- <pid>`

#[cfg(windows)]
fn main() {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    let pid: u32 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .expect("usage: x11_windows <pid>");
    unsafe extern "system" fn each(window: HWND, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
        list.push(window);
        true.into()
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = EnumWindows(Some(each), LPARAM(&mut all as *mut _ as isize));
    }
    for window in all {
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
        if owner != pid {
            continue;
        }
        let mut title = [0u16; 256];
        let n = unsafe { GetWindowTextW(window, &mut title) } as usize;
        let id = unsafe {
            SHGetPropertyStoreForWindow::<IPropertyStore>(window)
                .and_then(|s| s.GetValue(&PKEY_AppUserModel_ID))
                .and_then(|v| PropVariantToStringAlloc(&v))
                .map(|t| t.to_string().unwrap_or_default())
                .unwrap_or_default()
        };
        println!(
            "{:#x} visible={} {:?} aumid={id:?}",
            window.0 as usize,
            unsafe { IsWindowVisible(window).as_bool() },
            String::from_utf16_lossy(&title[..n]),
        );
    }
}

#[cfg(not(windows))]
fn main() {}
