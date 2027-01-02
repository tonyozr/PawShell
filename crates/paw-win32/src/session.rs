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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
};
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

/// Exit code of PawShell when it ends because the Windows session does:
/// pawsession then neither starts it again nor shows the chooser.
pub const SESSION_END_EXIT_CODE: i32 = 76;

/// Is the Windows session ending (sign-out, restart, shutdown)?
pub fn ending() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Is the program quitting because the session ends? Asked while it quits:
/// GPUI quits right inside `WM_ENDSESSION`, a message sent by the system,
/// while a quit of our own comes from the message loop.
pub fn quitting_for_session_end() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::InSendMessage;
    ending() || unsafe { InSendMessage() }.as_bool()
}

/// Ends the Windows session.
pub fn sign_out() -> anyhow::Result<()> {
    unsafe { ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_FLAG_PLANNED) }.context("ExitWindowsEx")
}

/// Is Alt held right now?
pub fn alt_held() -> bool {
    unsafe { GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000 != 0 }
}

/// Is Shift, Ctrl or Alt held right now? (Shows the chooser even when
/// it is set to skip.)
pub fn modifier_held() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU]
        .iter()
        .any(|vk| unsafe { GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000 != 0 })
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
    allow_shutdown()?;
    unsafe { ExitWindowsEx(how, SHTDN_REASON_FLAG_PLANNED) }.context("ExitWindowsEx")
}

/// Shutting down and sleep need a privilege every user has, but disabled.
pub(crate) fn allow_shutdown() -> anyhow::Result<()> {
    use windows::Win32::Foundation::{HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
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
        Ok(())
    }
}

/// Takes this process's environment afresh from the registry (the user's
/// and the machine's variables), as Explorer does when told the
/// environment changed: a variable set after sign-in reaches the programs
/// started from now on. Variables not in the registry (ours, like
/// DISPLAY) are kept.
pub fn refresh_environment() {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut fresh = Vec::new();
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut block = std::ptr::null_mut();
        let made = CreateEnvironmentBlock(&mut block, Some(token), false);
        let _ = CloseHandle(token);
        if made.is_err() || block.is_null() {
            return;
        }
        // NUL-separated `name=value` strings, ended by an empty one.
        let mut at = block as *const u16;
        loop {
            let len = (0..).take_while(|&i| *at.add(i) != 0).count();
            if len == 0 {
                break;
            }
            let entry = String::from_utf16_lossy(std::slice::from_raw_parts(at, len));
            // Skip `=C:=C:\…`, the per-drive directories.
            if let Some((name, value)) = entry[1..].split_once('=') {
                fresh.push((format!("{}{name}", &entry[..1]), value.to_string()));
            }
            at = at.add(len + 1);
        }
        let _ = DestroyEnvironmentBlock(block);
    }
    let mut changed = 0;
    for (name, value) in fresh {
        if name.starts_with('=') || std::env::var(&name).ok().as_deref() == Some(&value) {
            continue;
        }
        // SAFETY: on Windows the environment is the OS's, which locks it;
        // std's own lock is taken too.
        unsafe { std::env::set_var(&name, &value) };
        changed += 1;
    }
    if changed > 0 {
        log::info!("environment: {changed} variables taken from the registry");
    }
}
