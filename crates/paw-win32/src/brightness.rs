//! How bright a display is: a laptop's own through WMI, others over DDC/CI,
//! where they know it. All of it is slow: not for the UI thread.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use anyhow::Context as _;
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_FLAG_RETURN_WBEM_COMPLETE, WbemLocator,
};
use windows::core::{BSTR, HSTRING, IUnknown, Param, w};

/// The display's own numbers for dark and bright (DDC/CI).
static RANGES: Mutex<Option<HashMap<u64, (u32, u32)>>> = Mutex::new(None);

/// 0.0 – 1.0; `None` if the display does not say.
pub fn get(monitor: u64) -> Option<f32> {
    if let Some(panel) = Panel::of(monitor) {
        return Some(panel.level as f32 / 100.);
    }
    let (min, now, max) = with_monitor(monitor, |handle| {
        let (mut min, mut now, mut max) = (0, 0, 0);
        let read = unsafe { GetMonitorBrightness(handle, &mut min, &mut now, &mut max) };
        (read != 0 && max > min).then_some((min, now, max))
    })?;
    let mut ranges = RANGES.lock().unwrap_or_else(PoisonError::into_inner);
    (ranges.get_or_insert_default()).insert(monitor, (min, max));
    Some((now.clamp(min, max) - min) as f32 / (max - min) as f32)
}

pub fn set(monitor: u64, level: f32) -> anyhow::Result<()> {
    let level = level.clamp(0., 1.);
    let ranges = RANGES.lock().unwrap_or_else(PoisonError::into_inner);
    let range = ranges.as_ref().and_then(|r| r.get(&monitor)).copied();
    drop(ranges);
    let Some((min, max)) = range else {
        let panel = Panel::of(monitor).context("the display does not say how bright it is")?;
        return panel.set((level * 100.).round() as u8);
    };
    let value = min + (level * (max - min) as f32).round() as u32;
    with_monitor(monitor, |handle| {
        (unsafe { SetMonitorBrightness(handle, value) } != 0).then_some(())
    })
    .context("SetMonitorBrightness")
}

/// Runs `f` with the first display behind `monitor` that has an answer.
fn with_monitor<T>(monitor: u64, f: impl Fn(HANDLE) -> Option<T>) -> Option<T> {
    let monitor = HMONITOR(monitor as usize as *mut _);
    unsafe {
        let mut count = 0;
        GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).ok()?;
        let mut all = vec![PHYSICAL_MONITOR::default(); count as usize];
        GetPhysicalMonitorsFromHMONITOR(monitor, &mut all).ok()?;
        let found = all.iter().find_map(|m| f(m.hPhysicalMonitor));
        let _ = DestroyPhysicalMonitors(&all);
        found
    }
}

/// A display built in, whose driver sets the brightness.
struct Panel {
    services: IWbemServices,
    /// Its `InstanceName`.
    name: String,
    /// Percent.
    level: i32,
}

impl Panel {
    fn of(monitor: u64) -> Option<Panel> {
        let wanted = instance(&crate::wallpaper::name_of(monitor)?)?;
        let services = services()
            .inspect_err(|err| log::debug!("brightness: {err}"))
            .ok()?;
        // Fails where no display has it.
        let all = query(&services, "WmiMonitorBrightness").ok()?;
        all.iter().find_map(|found| {
            let name = property(found, "InstanceName")?.to_string();
            is_instance(&name, &wanted).then_some(())?;
            let level = i32::try_from(&property(found, "CurrentBrightness")?).ok()?;
            Some(Panel {
                services: services.clone(),
                name,
                level,
            })
        })
    }

    fn set(&self, percent: u8) -> anyhow::Result<()> {
        const CLASS: &str = "WmiMonitorBrightnessMethods";
        let method = w!("WmiSetBrightness");
        let all = query(&self.services, CLASS)?;
        let path = (all.iter())
            .find(|m| property(m, "InstanceName").is_some_and(|n| n.to_string() == self.name))
            .and_then(|m| property(m, "__PATH"))
            .context("the display's brightness cannot be set")?;
        unsafe {
            let mut class: Option<IWbemClassObject> = None;
            let flags = WBEM_FLAG_RETURN_WBEM_COMPLETE;
            (self.services).GetObject(&CLASS.into(), flags, None, Some(&mut class), None)?;
            let mut takes = None;
            let class = class.context(CLASS)?;
            class.GetMethod(method, 0, &mut takes, std::ptr::null_mut())?;
            let takes = takes.context("WmiSetBrightness")?.SpawnInstance(0)?;
            takes.Put(w!("Timeout"), 0, &VARIANT::from(0i32), 0)?;
            takes.Put(w!("Brightness"), 0, &VARIANT::from(percent.min(100)), 0)?;
            let path = BSTR::from(path.to_string());
            let method = BSTR::from("WmiSetBrightness");
            (self.services).ExecMethod(&path, &method, flags, None, &takes, None, None)?;
        }
        Ok(())
    }
}

fn services() -> windows::core::Result<IWbemServices> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let (place, none) = (BSTR::from(r"ROOT\WMI"), BSTR::new());
        let services = locator.ConnectServer(&place, &none, &none, &none, 0, &none, None)?;
        trust(&services)?;
        Ok(services)
    }
}

/// WMI acts as the user who asks. (Goes for this very interface only.)
fn trust(proxy: impl Param<IUnknown>) -> windows::core::Result<()> {
    const WINNT: u32 = 10;
    let level = (RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE);
    unsafe { CoSetProxyBlanket(proxy, WINNT, 0, None, level.0, level.1, None, EOAC_NONE) }
}

fn query(services: &IWbemServices, class: &str) -> windows::core::Result<Vec<IWbemClassObject>> {
    const PATIENCE_MS: i32 = 2000;
    let flags = WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY;
    let text = BSTR::from(format!("SELECT * FROM {class}"));
    let mut found = Vec::new();
    unsafe {
        let all = services.ExecQuery(&"WQL".into(), &text, flags, None)?;
        trust(&all)?;
        loop {
            let (mut one, mut count) = ([None], 0);
            all.Next(PATIENCE_MS, &mut one, &mut count).ok()?;
            match one {
                [Some(one)] if count > 0 => found.push(one),
                _ => return Ok(found),
            }
        }
    }
}

fn property(object: &IWbemClassObject, name: &str) -> Option<VARIANT> {
    let mut value = VARIANT::default();
    unsafe { object.Get(&HSTRING::from(name), 0, &mut value, None, None) }.ok()?;
    Some(value)
}

/// `\\?\DISPLAY#LGD1234#4&1a2b&0&UID8388688#{…}` as WMI writes it:
/// `DISPLAY\LGD1234\4&1a2b&0&UID8388688` (with `_0` after it).
fn instance(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.strip_prefix(r"\\?\")?.split('#').take(3).collect();
    (parts.len() == 3).then(|| parts.join(r"\"))
}

fn is_instance(name: &str, wanted: &str) -> bool {
    let name = name.rsplit_once('_').map_or(name, |(name, _)| name);
    name.eq_ignore_ascii_case(wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_by_name() {
        let path = r"\\?\DISPLAY#LGD1234#4&1a2b&0&UID8388688#{e6f07b5f-ee97-4a90}";
        let wanted = instance(path).unwrap();
        assert!(is_instance(
            r"DISPLAY\LGD1234\4&1a2b&0&UID8388688_0",
            &wanted
        ));
        assert!(!is_instance(r"DISPLAY\LGD1234\4&1a2b&0&UID4353_0", &wanted));
        assert_eq!(instance(r"\\.\DISPLAY1"), None);
    }

    /// WMI lets us ask; not every computer has a display that answers.
    #[test]
    fn wmi_answers() {
        let found = services().and_then(|s| query(&s, "WmiMonitorBrightness"));
        let denied = windows::core::HRESULT(0x80041003_u32 as i32);
        assert_ne!(found.err().map(|e| e.code()), Some(denied));
    }

    /// The displays there are: reads them, goes one step and back.
    #[test]
    #[ignore]
    fn steps() {
        for monitor in crate::system::monitors() {
            let id = monitor.handle;
            let started = std::time::Instant::now();
            println!(
                "WMI: {:?}",
                services().and_then(|s| query(&s, "WmiMonitorBrightness"))
            );
            let ids = services().and_then(|s| query(&s, "WmiMonitorID")).unwrap();
            let name = |id| property(id, "InstanceName").unwrap().to_string();
            println!("{:?}", ids.iter().map(name).collect::<Vec<_>>());
            println!(
                "{started:?} {:?}: {:?}",
                started.elapsed(),
                crate::wallpaper::name_of(id)
            );
            let Some(was) = get(id) else {
                println!("  does not say");
                continue;
            };
            let to = if was > 0.5 { was - 0.1 } else { was + 0.1 };
            let done = set(id, to);
            std::thread::sleep(std::time::Duration::from_millis(300));
            let now = get(id);
            set(id, was).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            println!("  {was} -> {to}: {done:?}, {now:?}, back at {:?}", get(id));
        }
    }
}
