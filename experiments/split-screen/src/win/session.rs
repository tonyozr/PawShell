//! The split itself, with administrator's rights: it puts the driver in,
//! shows the areas, and at the end leaves nothing behind. Nothing of it is
//! there between two sessions.

use std::{
    cell::RefCell, os::windows::process::CommandExt, path::PathBuf, process::Command, sync::Mutex,
};

use windows::Win32::{
    Devices::{DeviceAndDriverInstallation::*, Properties::*},
    Graphics::Gdi::{CreateDCW, DeleteDC, GetDeviceCaps, HORZSIZE, VERTSIZE},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        Cryptography::*,
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::CreateDirectoryW,
    System::{
        DataExchange::COPYDATASTRUCT, StationsAndDesktops::*,
        SystemInformation::GetSystemWindowsDirectoryW,
    },
    UI::Shell::IsUserAnAdmin,
};

use super::*;
use layout::{Area, Layout};

/// The hidden window of a session, by which the editor finds it.
pub const CLASS: PCWSTR = w!("PawSplitSession");
/// What the editor sends to end it.
pub const END: &str = "end";

const FILES: [(&str, &[u8]); 3] = [
    (
        "PawSplit.inf",
        include_bytes!("../../out/package/PawSplit.inf"),
    ),
    (
        "PawSplit.dll",
        include_bytes!("../../out/package/PawSplit.dll"),
    ),
    (
        "PawSplit.cat",
        include_bytes!("../../out/package/PawSplit.cat"),
    ),
];
const CERTIFICATE: &[u8] = include_bytes!("../../out/PawSplit.cer");

fn error(text: impl Into<String>) -> Error {
    Error::new(E_FAIL, text.into())
}

/// The same as in driver/Driver.h.
#[repr(C)]
struct PawMonitor {
    width: u32,
    height: u32,
    hz: u32,
    edid: [u8; 256],
}

/// The virtual monitors, there while this is.
struct Device(HSWDEVICE);

impl Device {
    fn new(areas: &[Area], panel: &Panel) -> Result<Self> {
        unsafe extern "system" fn made(
            _: HSWDEVICE,
            result: HRESULT,
            event: *const core::ffi::c_void,
            _: PCWSTR,
        ) {
            println!("device: {result:?}");
            unsafe { _ = SetEvent(HANDLE(event as _)) };
        }
        let monitors = areas.iter().enumerate().map(|(i, a)| PawMonitor {
            width: a.w as u32,
            height: a.h as u32,
            hz: panel.hz,
            edid: layout::edid(
                i,
                a,
                panel.hz,
                (
                    panel.mm.0 * a.w / panel.size.0,
                    panel.mm.1 * a.h / panel.size.1,
                ),
            ),
        });
        let mut monitors: Vec<_> = monitors.collect();
        // DEVPKEY_PawSplit_Monitors of the driver.
        let key = DEVPROPKEY {
            fmtid: GUID::from_u128(0x3d1b6c52_8a0e_4f0b_9c5d_2e7146b80a93),
            pid: 2,
        };
        let properties = [DEVPROPERTY {
            CompKey: DEVPROPCOMPKEY {
                Key: key,
                Store: DEVPROP_STORE_SYSTEM,
                LocaleName: PCWSTR::null(),
            },
            Type: DEVPROP_TYPE_BINARY,
            BufferSize: size_of_val(&monitors[..]) as u32,
            Buffer: monitors.as_mut_ptr() as _,
        }];
        unsafe {
            let event = CreateEventW(None, true, false, None)?;
            let ids = w!("PawSplit\0");
            let info = SW_DEVICE_CREATE_INFO {
                cbSize: size_of::<SW_DEVICE_CREATE_INFO>() as u32,
                pszInstanceId: w!("PawSplit"),
                pszzHardwareIds: ids,
                pszzCompatibleIds: ids,
                pszDeviceDescription: w!("PawSplit"),
                CapabilityFlags: (SWDeviceCapabilitiesRemovable.0
                    | SWDeviceCapabilitiesSilentInstall.0
                    | SWDeviceCapabilitiesDriverRequired.0) as u32,
                ..Default::default()
            };
            let device = SwDeviceCreate(
                w!("PawSplit"),
                w!("HTREE\\ROOT\\0"),
                &info,
                Some(&properties),
                Some(made),
                Some(event.0 as _),
            )?;
            let device = Device(device);
            WaitForSingleObject(event, 10_000);
            Ok(device)
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { SwDeviceClose(self.0) };
        // Another is made only after it is gone.
        let until = Instant::now() + Duration::from_secs(5);
        let there = || displays().is_ok_and(|all| all.0.iter().any(|p| own(&names(p).0)));
        while there() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The one real monitor.
pub struct Panel {
    pub size: (i32, i32),
    hz: u32,
    mm: (i32, i32),
}

impl Panel {
    pub fn find() -> Result<Self> {
        let all = displays()?;
        let real: Vec<_> = (0..all.0.len())
            .filter(|&i| !own(&names(&all.0[i]).0))
            .collect();
        let [i] = real[..] else {
            return Err(error(
                "Only one monitor can be split so far, and it must be the only one.",
            ));
        };
        let s = source(&all, i);
        let rate = all.0[i].targetInfo.refreshRate;
        let name = HSTRING::from(names(&all.0[i]).1);
        let mm = unsafe {
            let dc = CreateDCW(&name, &name, None, None);
            let mm = (
                GetDeviceCaps(Some(dc), HORZSIZE),
                GetDeviceCaps(Some(dc), VERTSIZE),
            );
            _ = DeleteDC(dc);
            mm
        };
        Ok(Panel {
            size: (s.width as i32, s.height as i32),
            hz: (rate.Numerator as f32 / rate.Denominator.max(1) as f32).round() as u32,
            mm: (mm.0.max(100), mm.1.max(100)),
        })
    }
}

thread_local! {
    static DEVICE: RefCell<Option<Device>> = const { RefCell::new(None) };
}

/// What the editor asked for and is not done yet.
static ASKED: Mutex<Option<String>> = Mutex::new(None);

pub fn asked() -> bool {
    ASKED.lock().unwrap().is_some()
}

fn windows_dir() -> PathBuf {
    let mut name = [0; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut name)) } as usize;
    PathBuf::from(String::from_utf16_lossy(&name[..n]))
}

fn pnputil(args: &[&str]) -> bool {
    let mut cmd = Command::new(windows_dir().join("System32").join("pnputil.exe"));
    let out = cmd.args(args).creation_flags(CREATE_NO_WINDOW.0).output();
    let ok = out.as_ref().is_ok_and(|o| o.status.success());
    println!("pnputil {args:?}: {}", if ok { "done" } else { "failed" });
    if let (false, Ok(o)) = (ok, &out) {
        println!("{}", String::from_utf8_lossy(&o.stdout));
    }
    ok
}

fn stores(mut each: impl FnMut(HCERTSTORE)) {
    for name in [w!("Root"), w!("TrustedPublisher")] {
        unsafe {
            let flags = CERT_OPEN_STORE_FLAGS(
                CERT_SYSTEM_STORE_LOCAL_MACHINE_ID << CERT_SYSTEM_STORE_LOCATION_SHIFT,
            );
            let name = Some(name.as_ptr() as _);
            if let Ok(store) = CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                Default::default(),
                None,
                flags,
                name,
            ) {
                each(store);
                _ = CertCloseStore(Some(store), 0);
            }
        }
    }
}

const ENCODING: CERT_QUERY_ENCODING_TYPE = X509_ASN_ENCODING;

fn put_in() -> Result<()> {
    let mut trusted = 0;
    stores(|store| unsafe {
        let add = CERT_STORE_ADD_REPLACE_EXISTING;
        let done = CertAddEncodedCertificateToStore(Some(store), ENCODING, CERTIFICATE, add, None);
        trusted += u32::from(done.is_ok());
    });
    if trusted != 2 {
        return Err(error("Windows did not take the driver's certificate."));
    }
    // Only administrators may write there, so nobody can change the files
    // before Windows takes them.
    let dir = windows_dir()
        .join("Temp")
        .join(format!("PawSplit-{}", std::process::id()));
    unsafe {
        let mut who = PSECURITY_DESCRIPTOR::default();
        let rights = w!("D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)");
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights,
            SDDL_REVISION_1,
            &mut who,
            None,
        )?;
        let who = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: who.0,
            bInheritHandle: false.into(),
        };
        // Fails if somebody made it before.
        CreateDirectoryW(&HSTRING::from(dir.as_os_str()), Some(&who))?;
    }
    let written = FILES
        .iter()
        .all(|(name, bytes)| std::fs::write(dir.join(name), bytes).is_ok());
    let inf = dir.join("PawSplit.inf");
    let done = written && pnputil(&["/add-driver", &inf.to_string_lossy()]);
    _ = std::fs::remove_dir_all(&dir);
    if done {
        Ok(())
    } else {
        Err(error("Windows did not take the driver."))
    }
}

/// Devices whose names begin so, there or not.
fn devices(enumerator: PCWSTR, start: &str) -> Vec<String> {
    unsafe {
        let mut size = 0;
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR;
        if CM_Get_Device_ID_List_SizeW(&mut size, enumerator, flags) != CR_SUCCESS {
            return Vec::new();
        }
        let mut list = vec![0; size as usize];
        if CM_Get_Device_ID_ListW(enumerator, &mut list, flags) != CR_SUCCESS {
            return Vec::new();
        }
        let all = list.split(|&c| c == 0).map(String::from_utf16_lossy);
        all.filter(|id| id.to_uppercase().starts_with(start))
            .collect()
    }
}

/// Takes everything away, also what a session that was cut short has left.
pub fn clean() {
    DEVICE.with(|d| drop(d.try_borrow_mut().ok().and_then(|mut d| d.take())));
    for id in devices(w!("SWD"), "SWD\\PAWSPLIT\\")
        .iter()
        .chain(&devices(w!("DISPLAY"), "DISPLAY\\PAW50"))
    {
        pnputil(&["/remove-device", id]);
    }
    for file in std::fs::read_dir(windows_dir().join("INF"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = file.file_name().to_string_lossy().to_lowercase();
        if !(name.starts_with("oem") && name.ends_with(".inf")) {
            continue;
        }
        let text = std::fs::read(file.path()).unwrap_or_default();
        if text.windows(24).any(|w| w == b"CatalogFile=PawSplit.cat") {
            pnputil(&["/delete-driver", &name, "/uninstall"]);
        }
    }
    let mut left = 0;
    stores(|store| unsafe {
        // Each is gone from the store before the next is looked for.
        loop {
            let found = CertFindCertificateInStore(
                store,
                ENCODING,
                0,
                CERT_FIND_SUBJECT_STR,
                Some(w!("PawSplit").as_ptr() as _),
                None,
            );
            if found.is_null() {
                break;
            }
            if CertDeleteCertificateFromStore(found).is_err() {
                left += 1;
                break;
            }
        }
    });
    println!("certificates left: {left}");
}

unsafe extern "system" fn hidden(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_DISPLAYCHANGE => CHANGED.store(true, Ordering::Relaxed),
        WM_COPYDATA => unsafe {
            let data = &*(lp.0 as *const COPYDATASTRUCT);
            if data.cbData > 1000 || data.lpData.is_null() {
                return LRESULT(0);
            }
            let bytes = std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize);
            *ASKED.lock().unwrap() = Some(String::from_utf8_lossy(bytes).into_owned());
            return LRESULT(1);
        },
        // Windows ends the program when this returns.
        WM_ENDSESSION if wp.0 != 0 => {
            clean();
            std::process::exit(0);
        }
        _ => return unsafe { DefWindowProcW(w, m, wp, lp) },
    }
    LRESULT(0)
}

fn hidden_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(hidden),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        });
        let style = WS_EX_TOOLWINDOW;
        let window = CreateWindowExW(
            style,
            CLASS,
            CLASS,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        // The editor has fewer rights than this.
        ChangeWindowMessageFilterEx(window, WM_COPYDATA, MSGFLT_ALLOW, None)?;
        Ok(window)
    }
}

/// Whether the lock screen or a question about rights is shown, which no
/// program can copy.
pub fn secure() -> bool {
    unsafe {
        match OpenInputDesktop(Default::default(), false, DESKTOP_READOBJECTS) {
            Ok(desktop) => {
                _ = CloseDesktop(desktop);
                false
            }
            Err(_) => true,
        }
    }
}

fn pump() {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
        if msg.message == WM_HOTKEY {
            *ASKED.lock().unwrap() = Some(END.into());
        }
        unsafe { DispatchMessageW(&msg) };
    }
}

/// Set while the monitors are in place, for `bring_back`.
static PLACED: AtomicBool = AtomicBool::new(false);

/// The panel is a monitor still, and Windows leaves and opens windows there,
/// where nobody sees them. This moves them to the same place on the areas.
/// Runs till the program ends.
fn bring_back(areas: &Mutex<Vec<Area>>, (w, h): (i32, i32)) {
    unsafe extern "system" fn each(window: HWND, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
        true.into()
    }
    // Those that do not want to be moved are left alone after some tries.
    let mut tries: Vec<(HWND, u32)> = Vec::new();
    loop {
        std::thread::sleep(Duration::from_millis(150));
        if !PLACED.load(Ordering::Relaxed) {
            continue;
        }
        let mut all: Vec<HWND> = Vec::new();
        unsafe { _ = EnumWindows(Some(each), LPARAM(&raw mut all as isize)) };
        tries.retain(|t| all.contains(&t.0));
        for window in all {
            let mut r = RECT::default();
            let (cx, cy, zoomed) = unsafe {
                let style = WINDOW_EX_STYLE(GetWindowLongW(window, GWL_EXSTYLE) as u32);
                if !IsWindowVisible(window).as_bool()
                    || IsIconic(window).as_bool()
                    || (style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)).0 != 0
                    || GetWindowRect(window, &mut r).is_err()
                {
                    continue;
                }
                let middle = ((r.left + r.right) / 2 - w, (r.top + r.bottom) / 2 - h);
                (middle.0, middle.1, IsZoomed(window).as_bool())
            };
            let on_panel = (0..w).contains(&cx) && (0..h).contains(&cy);
            if !on_panel || ours(window) || of_system(window) {
                continue;
            }
            let tried = match tries.iter().position(|t| t.0 == window) {
                Some(i) => &mut tries[i].1,
                None => {
                    tries.push((window, 0));
                    &mut tries.last_mut().unwrap().1
                }
            };
            *tried += 1;
            if *tried > 20 {
                continue;
            }
            let place = moved(r, zoomed, &areas.lock().unwrap(), (w, h));
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            let (wide, high) = (place.right - place.left, place.bottom - place.top);
            unsafe { _ = SetWindowPos(window, None, place.left, place.top, wide, high, flags) };
        }
    }
}

/// Where a window on the panel goes. One that fills the panel fills the area
/// where its middle is, with its frame outside as before.
fn moved(r: RECT, zoomed: bool, areas: &[Area], (w, h): (i32, i32)) -> RECT {
    let (left, top, right, bottom) = (r.left - w, r.top - h, r.right - w, r.bottom - h);
    let fills = left <= 0 && top <= 0 && right >= w && bottom >= h;
    let (x, y) = ((left + right) / 2, (top + bottom) / 2);
    match areas.iter().find(|a| a.has(x, y)) {
        Some(a) if zoomed || fills => RECT {
            left: a.x + left,
            top: a.y + top,
            right: a.x + a.w + right - w,
            bottom: a.y + a.h + bottom - h,
        },
        _ => RECT {
            left,
            top,
            right,
            bottom,
        },
    }
}

/// The input panel and the like: one on each monitor, not seen.
fn of_system(window: HWND) -> bool {
    let mut name = [0; 64];
    let n = unsafe { GetClassNameW(window, &mut name) } as usize;
    String::from_utf16_lossy(&name[..n]) == "Windows.UI.Core.CoreWindow"
}

/// Whether a window is of PawShell, which places its own: of a program in
/// the same folder.
fn ours(window: HWND) -> bool {
    unsafe {
        let mut id = 0;
        GetWindowThreadProcessId(window, Some(&mut id));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else {
            return false;
        };
        let (mut name, mut n) = ([0; 1024], 1024);
        let got = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(name.as_mut_ptr()),
            &mut n,
        );
        _ = CloseHandle(process);
        let path = PathBuf::from(String::from_utf16_lossy(&name[..n as usize]));
        let own = std::env::current_exe().unwrap_or_default();
        got.is_ok() && path.parent() == own.parent()
    }
}

pub fn run(text: &str, seconds: Option<u64>) -> Result<()> {
    if !unsafe { IsUserAnAdmin() }.as_bool() {
        return Err(error("This needs administrator's rights."));
    }
    if unsafe { FindWindowW(CLASS, None) }.is_ok() {
        return Err(error("The screen is split already."));
    }
    let panel = Panel::find()?;
    let wrong = || error("This is not a way to split the screen.");
    let mut layout = Layout::parse(text, panel.size).ok_or_else(wrong)?;
    if layout.areas.len() < 2 {
        return Ok(());
    }
    struct Clean;
    impl Drop for Clean {
        fn drop(&mut self) {
            clean();
        }
    }
    let hidden = hidden_window()?;
    clean();
    let _clean = Clean;
    put_in()?;
    hotkey()?;
    let end = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    let areas = std::sync::Arc::new(Mutex::new(Vec::new()));
    let (known, size) = (areas.clone(), panel.size);
    std::thread::spawn(move || bring_back(&known, size));
    loop {
        *areas.lock().unwrap() = layout.areas.clone();
        // The editor reads it.
        unsafe { SetWindowTextW(hidden, &HSTRING::from(layout.text()))? };
        let device = Device::new(&layout.areas, &panel)?;
        DEVICE.set(Some(device));
        let why = show(&layout, &panel, end);
        PLACED.store(false, Ordering::Relaxed);
        let why = why?;
        println!("why: {why:?}");
        let mut next = layout.clone();
        match why {
            Why::End => return Ok(()),
            Why::Secure => {
                // The panel is a monitor of its own again, and shows it.
                drop(DEVICE.take());
                while secure() && !asked() {
                    pump();
                    std::thread::sleep(Duration::from_millis(100));
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            Why::Asked | Why::Look => {}
        }
        if let Some(text) = ASKED.lock().unwrap().take() {
            if text == END {
                return Ok(());
            }
            next = Layout::parse(&text, panel.size).unwrap_or(next);
            if next.areas.len() < 2 {
                return Ok(());
            }
        }
        drop(DEVICE.take());
        layout = next;
    }
}

/// Where each monitor belongs: as on the panel. The panel is out of the way:
/// it touches the others by a corner only, so the pointer does not get there.
fn home(name: &str, areas: &[Area], panel: &Panel) -> Area {
    let number = name.strip_prefix(OWN).and_then(|n| n.parse::<usize>().ok());
    let (w, h) = panel.size;
    let out = Area { x: w, y: h, w, h };
    number
        .and_then(|n| areas.get(n.wrapping_sub(1)).copied())
        .unwrap_or(out)
}

/// Whether all are there, and each where it belongs.
fn state(all: &Paths, areas: &[Area], panel: &Panel) -> (bool, bool) {
    let monitors = all
        .0
        .iter()
        .enumerate()
        .map(|(i, path)| (names(path).0, source(all, i)));
    let monitors: Vec<_> = monitors.collect();
    let there = monitors.iter().filter(|m| own(&m.0)).count() == areas.len();
    let placed = monitors.iter().all(|(name, s)| {
        let h = home(name, areas, panel);
        (s.position.x, s.position.y, s.width as i32, s.height as i32) == (h.x, h.y, h.w, h.h)
    });
    (there && monitors.len() == areas.len() + 1, placed)
}

fn arrange(mut all: Paths, areas: &[Area], panel: &Panel) -> Result<()> {
    for path in &all.0 {
        let home = home(&names(path).0, areas, panel);
        let mode = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
        let s = unsafe { &mut all.1[mode].Anonymous.sourceMode };
        (s.position.x, s.position.y) = (home.x, home.y);
        (s.width, s.height) = (home.w as u32, home.h as u32);
    }
    // Not saved: Windows goes back by itself.
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    WIN32_ERROR(unsafe { SetDisplayConfig(Some(&all.0), Some(&all.1), flags) } as u32).ok()
}

fn show(layout: &Layout, panel: &Panel, end: Option<Instant>) -> Result<Why> {
    let areas = &layout.areas;
    let start = Instant::now();
    let mut extended = false;
    let mut fixed: Vec<Instant> = Vec::new();
    // HDR that does not come is not asked for without end.
    let mut tries = 3;
    loop {
        // One change comes as several.
        std::thread::sleep(Duration::from_millis(300));
        pump();
        if asked() {
            return Ok(Why::Asked);
        }
        if secure() {
            return Ok(Why::Secure);
        }
        CHANGED.store(false, Ordering::Relaxed);
        PLACED.store(false, Ordering::Relaxed);
        let all = displays()?;
        let (there, placed) = state(&all, areas, panel);
        if !there {
            if start.elapsed() > Duration::from_secs(3) && !extended {
                // They may be there, but not in use.
                unsafe { SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND) };
                extended = true;
            }
            fixed.retain(|t| t.elapsed() < Duration::from_secs(12));
            fixed.push(Instant::now());
            if fixed.len() > 30 {
                return Err(error("The new monitors did not come."));
            }
            continue;
        }
        if !placed {
            fixed.retain(|t| t.elapsed() < Duration::from_secs(12));
            fixed.push(Instant::now());
            if fixed.len() > 30 {
                return Err(error("The new monitors do not stay in place."));
            }
            println!("not in place, put back");
            arrange(all, areas, panel)?;
            continue;
        }
        PLACED.store(true, Ordering::Relaxed);
        if tries > 0 && colour::follow(&all) {
            tries -= 1;
            continue;
        }
        let mut parts = Vec::new();
        let mut place = RECT::default();
        for path in &all.0 {
            let (name, gdi) = names(path);
            if own(&name) {
                let a = home(&name, areas, panel);
                parts.push((
                    gdi,
                    piece(0, 0, a.w as u32, a.h as u32),
                    (a.x as u32, a.y as u32),
                ));
            } else {
                place = output(&gdi)?.2;
            }
        }
        let window = window(place)?;
        let size = (panel.size.0 as u32, panel.size.1 as u32);
        let screen = Screen::new(window, size, &parts, layout.tear);
        let result = screen.and_then(|mut s| super::run(&mut s, end, tries > 0));
        unsafe { _ = DestroyWindow(window) };
        match result {
            Ok(Why::Look) => {}
            // The GPU was reset, or the monitors change just now.
            Err(e) if fixed.len() < 10 => {
                println!("anew after {e}");
                fixed.push(Instant::now());
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_go_to_the_same_place_on_the_areas() {
        let r = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let half = |x| Area {
            x,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let (areas, size) = ([half(0), half(2560)], (5120, 1440));
        // Discord as it was found lost.
        let found = moved(r(7164, 1615, 9042, 2549), false, &areas, size);
        assert_eq!(found, r(2044, 175, 3922, 1109));
        let zoomed = moved(r(5112, 1432, 10248, 2888), true, &areas, size);
        assert_eq!(zoomed, r(2552, -8, 5128, 1448));
        let game = moved(r(5120, 1440, 10240, 2880), false, &areas, size);
        assert_eq!(game, r(2560, 0, 5120, 1440));
    }

    /// With the real windows: those beyond the screen, where the panel is
    /// during a split, come back.
    #[test]
    #[ignore]
    fn brings_real_windows_back() {
        let half = |x| Area {
            x,
            y: 0,
            w: 2560,
            h: 1440,
        };
        let areas = std::sync::Arc::new(Mutex::new(vec![half(0), half(2560)]));
        PLACED.store(true, Ordering::Relaxed);
        std::thread::spawn(move || bring_back(&areas, (5120, 1440)));
        std::thread::sleep(Duration::from_secs(2));
    }
}
