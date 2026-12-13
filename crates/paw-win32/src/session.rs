//! Session management: which shell Winlogon starts for this user, starting
//! Explorer as the real shell, signing out.
//!
//! PawShell registers `pawsession.exe` as the *per-user* shell
//! (`HKCU\...\Winlogon\Shell`), which needs no administrator rights and
//! leaves other users untouched.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Shutdown::{EWX_LOGOFF, ExitWindowsEx, SHTDN_REASON_FLAG_PLANNED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{HSTRING, w};

const WINLOGON: &str = r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon";

/// The per-user shell, if one is set.
pub fn user_shell() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(WINLOGON),
            w!("Shell"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    status
        .is_ok()
        .then(|| crate::from_wide(&buf[..(size as usize / 2)]))
}

/// Sets (`Some`) or removes (`None`) the per-user shell.
pub fn set_user_shell(command: Option<&str>) -> anyhow::Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(WINLOGON),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()
        .context("opening Winlogon key")?;
        let result = match command {
            Some(command) => {
                let wide: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                RegSetValueExW(key, w!("Shell"), None, REG_SZ, Some(bytes))
                    .ok()
                    .context("writing Shell")
            }
            None => {
                let status = RegDeleteValueW(key, w!("Shell"));
                if status.is_ok() || status == ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("deleting Shell: {status:?}"))
                }
            }
        };
        let _ = RegCloseKey(key);
        result
    }
}

/// Makes `pawsession.exe` the shell Winlogon starts for this user.
pub fn install(pawsession: &Path) -> anyhow::Result<()> {
    set_user_shell(Some(&format!("\"{}\"", pawsession.display())))
}

/// Restores the system default shell (Explorer) for this user.
pub fn uninstall() -> anyhow::Result<()> {
    set_user_shell(None)
}

pub fn explorer_running_as_shell() -> bool {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None).is_ok() }
}

/// Starts Explorer as the shell (taskbar, desktop), not as a file window.
///
/// Explorer only becomes the shell when the configured shell is Explorer,
/// so the per-user value is pointed at it while Explorer starts, then put
/// back. Should anything fail midway, the user is left with Explorer as
/// shell: the safe default.
pub fn start_explorer_shell() -> anyhow::Result<()> {
    let previous = user_shell();
    set_user_shell(Some("explorer.exe"))?;
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let spawned = std::process::Command::new(Path::new(&windir).join("explorer.exe")).spawn();
    let deadline = Instant::now() + Duration::from_secs(30);
    while spawned.is_ok() && !explorer_running_as_shell() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    set_user_shell(previous.as_deref())?;
    spawned.context("starting explorer.exe")?;
    Ok(())
}

/// Ends the Windows session.
pub fn sign_out() -> anyhow::Result<()> {
    unsafe { ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_FLAG_PLANNED) }.context("ExitWindowsEx")
}

/// Is Shift held right now? (Shows the chooser even when it is set to skip.)
pub fn shift_held() -> bool {
    unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000 != 0 }
}

/// Locks the workstation (same as Win+L).
pub fn lock() -> anyhow::Result<()> {
    unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.context("LockWorkStation")
}

/// Restarts the computer. Apps may still object (unsaved work), as with
/// Explorer's Restart.
pub fn restart() -> anyhow::Result<()> {
    power_off(windows::Win32::System::Shutdown::EWX_REBOOT)
}

/// Shuts the computer down.
pub fn shut_down() -> anyhow::Result<()> {
    power_off(windows::Win32::System::Shutdown::EWX_POWEROFF)
}

fn power_off(how: windows::Win32::System::Shutdown::EXIT_WINDOWS_FLAGS) -> anyhow::Result<()> {
    use windows::Win32::Foundation::{HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        // Shutting down needs a privilege every user has, but disabled.
        let mut token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .context("OpenProcessToken")?;
        let mut luid = LUID::default();
        LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid).context("LookupPrivilegeValue")?;
        let mut privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        privileges.Privileges[0].Luid = luid;
        privileges.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None)
            .context("AdjustTokenPrivileges")?;
        let _ = windows::Win32::Foundation::CloseHandle(token);
        ExitWindowsEx(how, SHTDN_REASON_FLAG_PLANNED).context("ExitWindowsEx")
    }
}
