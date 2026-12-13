//! Is ImmersiveShell available, and which of its services answer?
use std::ffi::c_void;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IServiceProvider,
};
use windows::core::{GUID, Interface};
fn main() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let sp: IServiceProvider = match CoCreateInstance(
            &GUID::from_u128(0xC2F03A33_21F5_47FA_B4BB_156362A2F239),
            None,
            CLSCTX_LOCAL_SERVER,
        ) {
            Ok(sp) => {
                println!("ImmersiveShell: available");
                sp
            }
            Err(e) => {
                println!("ImmersiveShell: {e}");
                return;
            }
        };
        for (name, sid, iid) in [
            (
                "ImmersiveMonitorService",
                0x47094E3A_0CF2_430F_806F_CF9E4F0F12DD_u128,
                0x4D4C1E64_E410_4FAA_BAFA_59CA069BFEC2_u128,
            ),
            (
                "ApplicationViewCollection",
                0x1841C6D7_4F9D_42C0_AF41_8747538F10E5,
                0x1841C6D7_4F9D_42C0_AF41_8747538F10E5,
            ),
        ] {
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = (Interface::vtable(&sp).QueryService)(
                Interface::as_raw(&sp),
                &GUID::from_u128(sid),
                &GUID::from_u128(iid),
                &mut out,
            );
            println!("{name}: {hr:?}");
        }
    }
}
