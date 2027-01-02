//! The battery and sleep.

use std::ffi::c_void;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use anyhow::Context as _;
use paw_core::power::{Battery, Warning};
use windows::Win32::Foundation::{HANDLE, LPARAM, LocalFree, WPARAM};
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, GetPwrCapabilities, GetSystemPowerStatus,
    PowerGetActiveScheme, PowerReadDCValueIndex, PowerSettingRegisterNotification,
    SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS, SetSuspendState,
};
use windows::Win32::System::SystemServices::{
    GUID_ACDC_POWER_SOURCE, GUID_BATTERY_DISCHARGE_LEVEL_0, GUID_BATTERY_DISCHARGE_LEVEL_1,
    GUID_BATTERY_PERCENTAGE_REMAINING, GUID_BATTERY_SUBGROUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_CALLBACK, GetShellWindow, PostMessageW, SC_MONITORPOWER, WM_SYSCOMMAND,
};
use windows::core::GUID;

/// Whether it charges is known only some time after the plug is in.
const SETTLES: Duration = Duration::from_secs(3);

/// The battery; `None` without one.
pub fn battery() -> Option<Battery> {
    let mut status = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut status) }.ok()?;
    read(&status, limits)
}

/// `limits`: the percentages to warn at, low and critical.
fn read(status: &SYSTEM_POWER_STATUS, limits: impl Fn() -> (u32, u32)) -> Option<Battery> {
    const CHARGING: u8 = 8;
    const NONE: u8 = 128;
    const UNKNOWN: u8 = 255;
    let (flag, percent) = (status.BatteryFlag, status.BatteryLifePercent);
    if flag == UNKNOWN || flag & NONE != 0 || percent == UNKNOWN {
        return None;
    }
    let plugged = status.ACLineStatus == 1;
    let level = f32::from(percent.min(100)) / 100.;
    // Windows tells only the time until it is empty.
    let seconds = Some(status.BatteryLifeTime).filter(|s| *s != u32::MAX && !plugged);
    let warning = (!plugged)
        .then(limits)
        .and_then(|(low, critical)| Warning::at(level, low as f32 / 100., critical as f32 / 100.));
    Some(Battery {
        level,
        plugged,
        charging: plugged && flag & CHARGING != 0,
        left: seconds.map(|s| Duration::from_secs(s.into())),
        warning,
    })
}

/// The levels of the power plan in use.
fn limits() -> (u32, u32) {
    let group = GUID_BATTERY_SUBGROUP;
    let value = |setting: &GUID, default: u32| unsafe {
        let mut scheme = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut scheme).is_err() {
            return default;
        }
        let mut value = 0;
        let read =
            PowerReadDCValueIndex(None, Some(scheme), Some(&group), Some(setting), &mut value);
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(scheme.cast())));
        if read == 0 { value } else { default }
    };
    (
        value(&GUID_BATTERY_DISCHARGE_LEVEL_1, 10),
        value(&GUID_BATTERY_DISCHARGE_LEVEL_0, 5),
    )
}

/// Calls `changed` with the battery now and whenever it changes.
pub fn watch(changed: impl Fn(Option<Battery>) + Send + 'static) {
    let run = move || {
        let (tx, rx) = channel::<()>();
        // For good, like the watch.
        let context: *const Sender<()> = Box::leak(Box::new(tx));
        let subscription = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(told),
            Context: context.cast_mut().cast(),
        };
        for setting in [GUID_BATTERY_PERCENTAGE_REMAINING, GUID_ACDC_POWER_SOURCE] {
            let mut handle = std::ptr::null_mut();
            let recipient = HANDLE((&raw const subscription).cast_mut().cast());
            let result = unsafe {
                PowerSettingRegisterNotification(
                    &setting,
                    DEVICE_NOTIFY_CALLBACK,
                    recipient,
                    &mut handle,
                )
            };
            if result.is_err() {
                log::warn!("battery not followed: {result:?}");
            }
        }
        let mut last = battery();
        changed(last.clone());
        let mut again = false;
        loop {
            again = match again {
                true => match rx.recv_timeout(SETTLES) {
                    Ok(()) => true,
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                false if rx.recv().is_ok() => true,
                false => return,
            };
            let now = battery();
            if now != last {
                last = now.clone();
                changed(now);
            }
        }
    };
    let spawned = std::thread::Builder::new()
        .name("paw-battery".into())
        .spawn(run);
    if let Err(err) = spawned {
        log::error!("battery thread: {err}");
    }
}

unsafe extern "system" fn told(context: *const c_void, _type: u32, _setting: *const c_void) -> u32 {
    let _ = unsafe { &*context.cast::<Sender<()>>() }.send(());
    0
}

fn capabilities() -> SYSTEM_POWER_CAPABILITIES {
    let mut can = SYSTEM_POWER_CAPABILITIES::default();
    unsafe { GetPwrCapabilities(&mut can) };
    can
}

fn has_sleep_state(can: &SYSTEM_POWER_CAPABILITIES) -> bool {
    can.SystemS1 || can.SystemS2 || can.SystemS3
}

pub fn can_sleep() -> bool {
    let can = capabilities();
    has_sleep_state(&can) || can.AoAc
}

/// Puts the computer to sleep; comes back once it is awake again.
pub fn sleep() -> anyhow::Result<()> {
    let can = capabilities();
    if has_sleep_state(&can) {
        crate::session::allow_shutdown()?;
        let slept = unsafe { SetSuspendState(false, false, false) };
        return slept
            .then_some(())
            .ok_or_else(windows::core::Error::from_thread)
            .context("SetSuspendState");
    }
    anyhow::ensure!(can.AoAc, "this computer has no sleep");
    // Modern standby begins as the display goes off.
    const OFF: LPARAM = LPARAM(2);
    let command = WPARAM(SC_MONITORPOWER as usize);
    unsafe { PostMessageW(Some(GetShellWindow()), WM_SYSCOMMAND, command, OFF) }
        .context("SC_MONITORPOWER")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(line: u8, flag: u8, percent: u8, seconds: u32) -> SYSTEM_POWER_STATUS {
        SYSTEM_POWER_STATUS {
            ACLineStatus: line,
            BatteryFlag: flag,
            BatteryLifePercent: percent,
            BatteryLifeTime: seconds,
            ..Default::default()
        }
    }

    #[test]
    fn reads_what_windows_says() {
        let read = |status| read(&status, || (10, 5));
        assert_eq!(read(status(1, 128, 255, u32::MAX)), None);
        assert_eq!(read(status(255, 255, 255, u32::MAX)), None);

        let used = read(status(0, 1, 72, 11400)).unwrap();
        assert_eq!(
            (used.percent(), used.plugged, used.charging),
            (72, false, false)
        );
        assert_eq!(used.describe(), "3 h 10 min left");
        assert_eq!(used.warning, None);
        assert_eq!(
            read(status(0, 2, 10, 900)).unwrap().warning,
            Some(Warning::Low)
        );
        let critical = read(status(0, 4, 5, u32::MAX)).unwrap();
        assert_eq!(
            (critical.warning, critical.left),
            (Some(Warning::Critical), None)
        );

        let charging = read(status(1, 8 | 4, 4, u32::MAX)).unwrap();
        assert!(charging.charging && charging.plugged);
        assert_eq!(charging.warning, None);
    }

    /// The power plan has both levels, in order.
    #[test]
    fn limits_of_the_plan() {
        let (low, critical) = limits();
        assert!(critical <= low && low <= 100, "{low} {critical}");
    }
}
