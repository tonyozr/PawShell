//! Starts a packaged app or a URI through the activation manager:
//! `--example activate -- <aumid> [uri]`.
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, IApplicationActivationManager, IShellItem,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromShellItem,
};
use windows::core::HSTRING;

fn main() -> windows::core::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let manager: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        let app = HSTRING::from(args[0].as_str());
        let pid = match args.get(1) {
            Some(uri) => {
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(uri.as_str()), None)?;
                let items: windows::Win32::UI::Shell::IShellItemArray =
                    SHCreateShellItemArrayFromShellItem(&item)?;
                manager.ActivateForProtocol(&app, &items)?
            }
            None => manager.ActivateApplication(&app, &HSTRING::new(), AO_NONE)?,
        };
        println!("started, pid {pid}");
    }
    Ok(())
}
