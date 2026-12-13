//! Experiment: start Windows' own immersive shell (what Explorer does) in
//! this process, then start a UWP app. `--example immersive_host -- [aumid] [seconds]`.
//! Builder: CImmersiveShellBuilder (twinui.pcshell.dll); its controller:
//! CImmersiveShellController (windows.immersiveshell.serviceprovider.dll).
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx,
};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, IApplicationActivationManager,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface};

const CLSID_IMMERSIVE_SHELL_BUILDER: GUID = GUID::from_u128(0xc71c41f1_ddad_42dc_a8fc_f5bfc61df957);
const IID_IMMERSIVE_SHELL_BUILDER2: GUID = GUID::from_u128(0x2eb59b15_1487_40ce_916e_ef65330dd224);

type Method0 = unsafe extern "system" fn(*mut c_void) -> HRESULT;
type CreateController = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;

unsafe fn slot<T: Copy>(object: *mut c_void, index: usize) -> T {
    unsafe {
        let vtable = *(object as *const *const usize);
        std::mem::transmute_copy(&*vtable.add(index))
    }
}

fn pump(duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn main() -> windows::core::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let app = args
        .first()
        .cloned()
        .unwrap_or("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into());
    let wait: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(20);
    unsafe {
        // Become the shell of a private desktop: Start checks that this
        // process owns the shell window (of the calling thread's desktop).
        use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, SetThreadDesktop};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WINDOW_EX_STYLE, WS_POPUP};
        let desktop = CreateDesktopW(
            windows::core::w!("PawImmersiveTest"),
            None,
            None,
            Default::default(),
            0x01FF,
            None,
        )?;
        SetThreadDesktop(desktop)?;
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("Static"),
            windows::core::w!("paw-test-shell"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            None,
            None,
        )?;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetShellWindow(hwnd: windows::Win32::Foundation::HWND) -> windows::core::BOOL;
        }
        println!(
            "SetShellWindow on private desktop: {:?}",
            SetShellWindow(window).as_bool()
        );
        // As explorer7 does before starting TwinUI: a Taskman window.
        let taskman = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::w!("Static"),
            windows::core::w!("paw-test-taskman"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;
        let user32 = windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!(
            "user32.dll"
        ))?;
        let set_taskman = windows::Win32::System::LibraryLoader::GetProcAddress(
            user32,
            windows::core::s!("SetTaskmanWindow"),
        )
        .expect("SetTaskmanWindow");
        let set_taskman: unsafe extern "system" fn(
            windows::Win32::Foundation::HWND,
        ) -> windows::core::BOOL = std::mem::transmute(set_taskman);
        println!("SetTaskmanWindow: {:?}", set_taskman(taskman).as_bool());
        println!(
            "RegisterShellHookWindow: {:?}",
            windows::Win32::UI::WindowsAndMessaging::RegisterShellHookWindow(taskman).as_bool()
        );
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let builder: IUnknown =
            CoCreateInstance(&CLSID_IMMERSIVE_SHELL_BUILDER, None, CLSCTX_INPROC_SERVER)?;
        println!("builder created");
        // CreateImmersiveShellController is in the interface laid at +0 in
        // the object (the one at +8 holds SetShellScenario).
        let base = builder.as_raw() as usize;
        let mut creator: *mut c_void = std::ptr::null_mut();
        for iid in [
            IID_IMMERSIVE_SHELL_BUILDER2,
            GUID::from_u128(0x1c56b3e4_e6ea_4ced_8a74_73b72c6bd435),
        ] {
            let mut p: *mut c_void = std::ptr::null_mut();
            let hr = builder.query(&iid, &mut p);
            println!("QI {iid:?}: {hr:?} at +{}", (p as usize).wrapping_sub(base));
            if hr.is_ok() && p as usize == base {
                creator = p;
            }
        }
        if creator.is_null() {
            println!("no interface at +0");
            return Ok(());
        }
        let mut controller: *mut c_void = std::ptr::null_mut();
        let hr = slot::<CreateController>(creator, 3)(creator, &mut controller);
        println!("CreateImmersiveShellController: {hr:?} -> {controller:?}");
        hr.ok()?;
        if controller.is_null() {
            return Ok(());
        }
        let t = Instant::now();
        let hr = slot::<Method0>(controller, 3)(controller);
        println!("Start: {hr:?} in {:?}", t.elapsed());
        pump(Duration::from_secs(2));
        match CoCreateInstance::<_, IUnknown>(
            &GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239),
            None,
            CLSCTX_LOCAL_SERVER,
        ) {
            Ok(_) => println!("ImmersiveShell is now available"),
            Err(e) => println!("ImmersiveShell: {e}"),
        }
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        let t = Instant::now();
        match manager.ActivateApplication(&HSTRING::from(app.as_str()), &HSTRING::new(), AO_NONE) {
            Ok(pid) => println!("activated {app}: pid {pid} in {:?}", t.elapsed()),
            Err(e) => println!("activation: {e} ({:?}) in {:?}", e.code(), t.elapsed()),
        }
        pump(Duration::from_secs(wait));
        let hr = slot::<Method0>(controller, 4)(controller);
        println!("Stop: {hr:?}");
    }
    Ok(())
}
