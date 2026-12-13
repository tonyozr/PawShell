//! Creates the two classes of windows.immersiveshell.serviceprovider.dll in
//! this process and asks them for the services UWP activation needs.
use std::ffi::c_void;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IServiceProvider,
};
use windows::core::{GUID, IUnknown, Interface};

fn main() {
    let classes = [
        GUID::from_u128(0x23650F94_13B8_4F39_B2C3_817E6564A756),
        GUID::from_u128(0x4075B76F_FCDC_43B6_B0B9_5A005B38B335),
    ];
    let services = [
        (
            GUID::from_u128(0x47094E3A_0CF2_430F_806F_CF9E4F0F12DD),
            GUID::from_u128(0x4D4C1E64_E410_4FAA_BAFA_59CA069BFEC2),
        ),
        (
            GUID::from_u128(0x848EAF0A_4435_4D6F_BCDF_8F42FFB38400),
            GUID::from_u128(0x848EAF0A_4435_4D6F_BCDF_8F42FFB38400),
        ),
    ];
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        for class in classes {
            match CoCreateInstance::<_, IUnknown>(&class, None, CLSCTX_INPROC_SERVER) {
                Err(e) => println!("{class:?}: create failed: {e}"),
                Ok(object) => {
                    println!("{class:?}: created");
                    match object.cast::<IServiceProvider>() {
                        Err(_) => println!("  no IServiceProvider"),
                        Ok(sp) => {
                            for (sid, iid) in services {
                                let mut out: *mut c_void = std::ptr::null_mut();
                                let hr = (Interface::vtable(&sp).QueryService)(
                                    Interface::as_raw(&sp),
                                    &sid,
                                    &iid,
                                    &mut out,
                                );
                                println!("  QueryService {sid:?}: {hr:?}");
                            }
                        }
                    }
                }
            }
        }
    }
}
