//! Reconnaissance for an own ImmersiveShell: registers a stand-in for the
//! class Explorer normally provides, starts a UWP app through the activation
//! manager and logs every interface and service asked of the stand-in.
//! `--example immersive_probe -- [aumid] [seconds]`. Nothing is written to
//! the registry: the registration lives only as long as this process.
#![allow(non_snake_case)]
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoRegisterClassObject, REGCLS_MULTIPLEUSE,
};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, IApplicationActivationManager,
};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface};

const CLSID_IMMERSIVE_SHELL: GUID = GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239);
const IID_IUNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_C000_000000000046);
const IID_ICLASSFACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_C000_000000000046);
const IID_ISERVICEPROVIDER: GUID = GUID::from_u128(0x6d5140c1_7436_11ce_8034_00aa006009fa);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
fn log(what: &str, guid: &GUID) {
    let t = START.get().map(|s| s.elapsed().as_millis()).unwrap_or(0);
    println!("[{t:>6} ms] {what} {guid:?}");
}

#[repr(C)]
struct Object {
    vtable: *const c_void,
}
unsafe impl Sync for Object {}

// --- the stand-in shell: IUnknown + IServiceProvider -------------------
#[repr(C)]
struct ShellVtbl {
    qi: unsafe extern "system" fn(*mut Object, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object) -> u32,
    release: unsafe extern "system" fn(*mut Object) -> u32,
    query_service: unsafe extern "system" fn(
        *mut Object,
        *const GUID,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
}
unsafe extern "system" fn add_ref(_: *mut Object) -> u32 {
    2
}
unsafe extern "system" fn release(_: *mut Object) -> u32 {
    1
}
unsafe extern "system" fn shell_qi(
    this: *mut Object,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let iid = unsafe { *iid };
    unsafe { *out = std::ptr::null_mut() };
    if iid == IID_IUNKNOWN || iid == IID_ISERVICEPROVIDER {
        unsafe { *out = this.cast() };
        return HRESULT(0);
    }
    log("shell QueryInterface (refused)", &iid);
    E_NOINTERFACE
}
unsafe extern "system" fn query_service(
    _: *mut Object,
    sid: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    unsafe { *out = std::ptr::null_mut() };
    log("QueryService service", unsafe { &*sid });
    log("             interface", unsafe { &*iid });
    E_NOINTERFACE
}
static SHELL_VTBL: ShellVtbl = ShellVtbl {
    qi: shell_qi,
    add_ref,
    release,
    query_service,
};
static SHELL: Object = Object {
    vtable: &SHELL_VTBL as *const _ as *const c_void,
};

// --- its class factory ---------------------------------------------------
#[repr(C)]
struct FactoryVtbl {
    qi: unsafe extern "system" fn(*mut Object, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Object) -> u32,
    release: unsafe extern "system" fn(*mut Object) -> u32,
    create: unsafe extern "system" fn(
        *mut Object,
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
    ) -> HRESULT,
    lock: unsafe extern "system" fn(*mut Object, i32) -> HRESULT,
}
unsafe extern "system" fn factory_qi(
    this: *mut Object,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let iid = unsafe { *iid };
    if iid == IID_IUNKNOWN || iid == IID_ICLASSFACTORY {
        unsafe { *out = this.cast() };
        return HRESULT(0);
    }
    unsafe { *out = std::ptr::null_mut() };
    E_NOINTERFACE
}
unsafe extern "system" fn create(
    _: *mut Object,
    _: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    log("CreateInstance for", unsafe { &*iid });
    unsafe { shell_qi(&SHELL as *const Object as *mut Object, iid, out) }
}
unsafe extern "system" fn lock(_: *mut Object, _: i32) -> HRESULT {
    HRESULT(0)
}
static FACTORY_VTBL: FactoryVtbl = FactoryVtbl {
    qi: factory_qi,
    add_ref,
    release,
    create,
    lock,
};
static FACTORY: Object = Object {
    vtable: &FACTORY_VTBL as *const _ as *const c_void,
};

fn main() -> windows::core::Result<()> {
    START.set(Instant::now()).ok();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let app = args
        .first()
        .cloned()
        .unwrap_or("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into());
    let wait: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(15);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let raw = &FACTORY as *const Object as *mut c_void;
        let factory = IUnknown::from_raw_borrowed(&raw).unwrap();
        let cookie = CoRegisterClassObject(
            &CLSID_IMMERSIVE_SHELL,
            factory,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )?;
        println!("stand-in ImmersiveShell registered (cookie {cookie})");
        // Is it reachable the way others would reach it?
        match CoCreateInstance::<_, IUnknown>(&CLSID_IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER) {
            Ok(_) => println!("CoCreateInstance(ImmersiveShell) now works"),
            Err(e) => println!("CoCreateInstance(ImmersiveShell): {e}"),
        }
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        println!("activating {app}");
        match manager.ActivateApplication(&HSTRING::from(app.as_str()), &HSTRING::new(), AO_NONE) {
            Ok(pid) => println!("activated, pid {pid}"),
            Err(e) => println!("activation: {e} ({:?})", e.code()),
        }
        println!("listening {wait} s for later calls…");
        std::thread::sleep(std::time::Duration::from_secs(wait));
        let _ = windows::Win32::System::Com::CoRevokeClassObject(cookie);
    }
    let _ = IUnknown::IID;
    Ok(())
}
