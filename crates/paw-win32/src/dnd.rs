//! Windows Focus Assist / Do Not Disturb.
//!
//! Reading and writing go through the undocumented Quiet Hours COM server
//! (`IQuietHoursSettings`) that Settings and Quick Settings use. The older
//! WNF quiet-hours state is only followed as a change signal: writing it
//! alone updates neither Settings nor the notification service on
//! Windows 11.
//!
//! COM runs on threads of our own (MTA). Calling it on the UI thread would
//! set the apartment before GPUI's OLE init and crash startup
//! (`RPC_E_CHANGED_MODE`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, s, w};

/// `QuietHoursSettings` local COM server.
const CLSID_QUIET_HOURS: GUID = GUID::from_u128(0xf533_21fa_34f8_4b7f_b9a3_3618_77cb_94cf);
/// `IQuietHoursSettings`.
const IID_QUIET_HOURS: GUID = GUID::from_u128(0x6bff_4732_81ec_4ffb_ae67_b6c1_bc29_631f);

const PROFILE_OFF: &str = "Microsoft.QuietHoursProfile.Unrestricted";
/// What Windows 11 "Do Not Disturb" selects (alarms still get through).
const PROFILE_ON: &str = "Microsoft.QuietHoursProfile.AlarmsOnly";

/// `WNF_SHEL_QUIETHOURS_ACTIVE_PROFILE_CHANGED` — change stamp only.
const QUIET_HOURS_WNF: u64 = 0x0D83_063E_A3BF_1C75;

type GetProfileFn = unsafe extern "system" fn(*mut std::ffi::c_void, *mut PWSTR) -> HRESULT;
type PutProfileFn = unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR) -> HRESULT;

fn init_com() {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// Runs Quiet Hours COM off the caller's thread (never the GPUI UI thread).
fn on_com_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    std::thread::scope(|scope| scope.spawn(work).join().ok())
}

/// A Quiet Hours settings object (`IUnknown` QueryInterface'd to the IID).
struct QuietHours(*mut std::ffi::c_void);

impl QuietHours {
    fn open() -> windows::core::Result<Self> {
        init_com();
        let unknown: windows::core::IUnknown =
            unsafe { CoCreateInstance(&CLSID_QUIET_HOURS, None, CLSCTX_LOCAL_SERVER)? };
        let mut raw = std::ptr::null_mut();
        unsafe { unknown.query(&IID_QUIET_HOURS, &mut raw).ok()? };
        Ok(Self(raw))
    }

    unsafe fn vtable(&self) -> *const usize {
        unsafe { *(self.0 as *const *const usize) }
    }

    /// `get_UserSelectedProfile` — vtable slot 3.
    fn user_selected(&self) -> Option<String> {
        self.get_profile_string(3)
    }

    /// `put_UserSelectedProfile` — vtable slot 4.
    fn set_user_selected(&self, profile: &str) -> windows::core::Result<()> {
        type Put = PutProfileFn;
        let put: Put = unsafe { std::mem::transmute(*self.vtable().add(4)) };
        let wide: Vec<u16> = profile.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { put(self.0, PCWSTR(wide.as_ptr())) }.ok()
    }

    /// `get_ActiveProfile` — vtable slot 12. What is in effect now (Win11
    /// DND / Focus / automatic rules), not only the user's pick.
    fn active(&self) -> Option<String> {
        self.get_profile_string(12)
    }

    fn get_profile_string(&self, slot: usize) -> Option<String> {
        type Get = GetProfileFn;
        let get: Get = unsafe { std::mem::transmute(*self.vtable().add(slot)) };
        let mut ptr = PWSTR::null();
        unsafe { get(self.0, &mut ptr) }.ok().ok()?;
        if ptr.is_null() {
            return None;
        }
        let text = unsafe { ptr.to_string().ok() };
        unsafe { CoTaskMemFree(Some(ptr.as_ptr() as *const _)) };
        text.filter(|s| !s.is_empty())
    }
}

impl Drop for QuietHours {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32 =
                    std::mem::transmute(*self.vtable().add(2));
                release(self.0);
            }
        }
    }
}

fn profile_is_on(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.contains("priorityonly") || lower.contains("alarmsonly")
}

fn read_is_on() -> Option<bool> {
    let settings = QuietHours::open().ok()?;
    // Active first: on Windows 11 UserSelectedProfile can stay unrestricted
    // while DND or a Focus session is on.
    if let Some(active) = settings.active() {
        return Some(profile_is_on(&active));
    }
    settings.user_selected().map(|p| profile_is_on(&p))
}

/// Whether Focus Assist / Do Not Disturb is on (`None` if unknown).
pub fn is_on() -> Option<bool> {
    on_com_thread(read_is_on).flatten()
}

/// Turns system Do Not Disturb on or off. `false` if Windows refused.
pub fn set(on: bool) -> bool {
    on_com_thread(move || {
        let Ok(settings) = QuietHours::open() else {
            log::warn!("Windows Do Not Disturb: QuietHoursSettings unavailable");
            return false;
        };
        let profile = if on { PROFILE_ON } else { PROFILE_OFF };
        match settings.set_user_selected(profile) {
            Ok(()) => true,
            Err(err) => {
                log::warn!("Windows Do Not Disturb could not be set: {err}");
                false
            }
        }
    })
    .unwrap_or(false)
}

/// Change stamp of the quiet-hours WNF state, if readable.
fn wnf_stamp() -> Option<u32> {
    type QueryFn = unsafe extern "system" fn(
        state: *const u64,
        type_id: *const std::ffi::c_void,
        scope: *const std::ffi::c_void,
        change_stamp: *mut u32,
        buffer: *mut std::ffi::c_void,
        size: *mut u32,
    ) -> i32;
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let query: QueryFn = std::mem::transmute(GetProcAddress(ntdll, s!("NtQueryWnfStateData"))?);
        let mut stamp = 0u32;
        let mut value = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = query(
            &QUIET_HOURS_WNF,
            std::ptr::null(),
            std::ptr::null(),
            &mut stamp,
            &mut value as *mut u32 as *mut _,
            &mut size,
        );
        (status >= 0).then_some(stamp)
    }
}

/// Follows Quiet Hours and calls `changed` whenever it flips.
pub fn watch(mut changed: impl FnMut(bool) + Send + 'static) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("paw-dnd".into())
        .spawn(move || {
            // This thread owns the MTA; read COM here directly (no nested
            // worker) so the watch loop stays cheap.
            init_com();
            let mut last = read_is_on();
            let mut last_stamp = wnf_stamp();
            let mut ticks = 0u32;
            if let Some(on) = last {
                changed(on);
            }
            loop {
                std::thread::sleep(Duration::from_millis(750));
                ticks = ticks.wrapping_add(1);
                let stamp = wnf_stamp();
                // Prefer the WNF stamp as a wake; also re-read COM every
                // few seconds in case the stamp is unavailable.
                let stamp_moved = stamp != last_stamp;
                last_stamp = stamp;
                if !stamp_moved && ticks % 4 != 0 {
                    continue;
                }
                let now = read_is_on();
                if now != last {
                    if let Some(on) = now {
                        log::info!(
                            "Windows Do Not Disturb {}",
                            if on { "on" } else { "off" }
                        );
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

#[cfg(test)]
mod tests {
    #[test]
    fn profile_names() {
        assert!(!super::profile_is_on(super::PROFILE_OFF));
        assert!(super::profile_is_on(super::PROFILE_ON));
        assert!(super::profile_is_on(
            "Microsoft.QuietHoursProfile.PriorityOnly"
        ));
    }
}
