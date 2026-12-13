//! `serve`: registers PawShell's IDesktopWallpaper for 20 s.
//! `query`: calls whoever provides IDesktopWallpaper, read-only.
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};
use windows::core::PCWSTR;

fn main() -> windows::core::Result<()> {
    env_logger::Builder::from_default_env()
        .filter_level(log::LevelFilter::Info)
        .init();
    if std::env::args().nth(1).as_deref() == Some("serve") {
        paw_win32::wallpaper_service::start();
        std::thread::sleep(std::time::Duration::from_secs(20));
        return Ok(());
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let w: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_LOCAL_SERVER)?;
        let count = w.GetMonitorDevicePathCount()?;
        println!("monitors: {count}");
        for i in 0..count {
            let id = w.GetMonitorDevicePathAt(i)?;
            let rect = w.GetMonitorRECT(PCWSTR(id.0))?;
            let path = w.GetWallpaper(PCWSTR(id.0))?;
            println!("  {} {rect:?} {}", id.to_string()?, path.to_string()?);
        }
        println!("common: {}", w.GetWallpaper(PCWSTR::null())?.to_string()?);
        println!("position: {:?}", w.GetPosition()?);
        println!("color: {:#08x}", w.GetBackgroundColor()?.0);
    }
    Ok(())
}
