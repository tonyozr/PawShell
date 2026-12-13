//! Prints top-level windows shown or hidden (any program) for a few
//! seconds: class, program, place. No contents. `watch_shows [seconds]`.
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;

static mut START: Option<Instant> = None;

unsafe extern "system" fn on_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    unsafe {
        if GetAncestor(hwnd, GA_ROOT) != hwnd {
            return;
        }
        let mut class = [0u16; 128];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let exe = image_name(pid);
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        #[allow(static_mut_refs)]
        let t = START.map(|s| s.elapsed().as_millis()).unwrap_or(0);
        let what = if event == EVENT_OBJECT_SHOW {
            "show"
        } else {
            "hide"
        };
        println!(
            "{t:>6} ms {what} {:?} {exe} {} ({},{} {}x{}) ex {ex:#x}",
            hwnd.0,
            String::from_utf16_lossy(&class[..n]),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top
        );
    }
}

fn image_name(pid: u32) -> String {
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("pid {pid}");
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        if !ok {
            return format!("pid {pid}");
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or_default().to_string()
    }
}

fn main() {
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    unsafe {
        START = Some(Instant::now());
        let hook = SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_HIDE,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );
        let end = Instant::now() + Duration::from_secs(secs);
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = UnhookWinEvent(hook);
    }
}
