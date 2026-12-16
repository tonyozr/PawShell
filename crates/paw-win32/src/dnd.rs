//! Windows Focus Assist / Do Not Disturb (Quiet Hours).
//!
//! There is no public API; the Action Center and Quick Settings write the
//! same WNF state (`WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED`). We read
//! and write that state the same way. If a future Windows drops it, the
//! calls fail and PawShell's own DND still works on its own.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{PCSTR, s, w};

/// `WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED`
const QUIET_HOURS: u64 = 0x0D83_063E_A3BF_1C75;

const OFF: u32 = 0;
/// Alarms only: what Windows 11 "Do Not Disturb" uses.
const ALARMS_ONLY: u32 = 2;

type QueryFn = unsafe extern "system" fn(
    state: *const u64,
    type_id: *const c_void,
    scope: *const c_void,
    change_stamp: *mut u32,
    buffer: *mut c_void,
    size: *mut u32,
) -> i32;

type UpdateFn = unsafe extern "system" fn(
    state: *const u64,
    buffer: *const c_void,
    length: u32,
    type_id: *const c_void,
    scope: *const c_void,
    matching_stamp: u32,
    check_stamp: u32,
) -> i32;

fn ntdll_fn(name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        GetProcAddress(ntdll, name)
    }
}

/// The quiet-hours profile (0 = off), if Windows will tell us.
fn profile() -> Option<u32> {
    let query: QueryFn = unsafe { std::mem::transmute(ntdll_fn(s!("NtQueryWnfStateData"))?) };
    let mut stamp = 0u32;
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        query(
            &QUIET_HOURS,
            std::ptr::null(),
            std::ptr::null(),
            &mut stamp,
            &mut value as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    if status < 0 {
        return None;
    }
    // No data yet means "never changed" = off.
    Some(if size >= 4 { value } else { OFF })
}

fn set_profile(value: u32) -> bool {
    let Some(update) = ntdll_fn(s!("NtUpdateWnfStateData")) else {
        return false;
    };
    let update: UpdateFn = unsafe { std::mem::transmute(update) };
    let status = unsafe {
        update(
            &QUIET_HOURS,
            &value as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
            std::ptr::null(),
            std::ptr::null(),
            0,
            0,
        )
    };
    status >= 0
}

/// Whether Focus Assist / Do Not Disturb is on (`None` if unknown).
pub fn is_on() -> Option<bool> {
    Some(profile()? != OFF)
}

/// Turns system Do Not Disturb on or off. `false` if Windows refused.
pub fn set(on: bool) -> bool {
    let wanted = if on { ALARMS_ONLY } else { OFF };
    if set_profile(wanted) {
        true
    } else {
        log::warn!("Windows Do Not Disturb could not be set");
        false
    }
}

/// Polls Quiet Hours and calls `changed` whenever it flips.
pub fn watch(mut changed: impl FnMut(bool) + Send + 'static) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("paw-dnd".into())
        .spawn(move || {
            let mut last = is_on();
            if let Some(on) = last {
                changed(on);
            }
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                let now = is_on();
                if now != last {
                    if let Some(on) = now {
                        log::info!("Windows Do Not Disturb {}", if on { "on" } else { "off" });
                        changed(on);
                    }
                    last = now;
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("Do Not Disturb watch: {err}");
    }
}
