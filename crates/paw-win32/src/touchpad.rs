//! The precision touchpad: swipes of three fingers and more, and what
//! Windows' settings give them.
//!
//! Windows tells no program of swipes that are not over its windows, so
//! they are made of the touchpad's reports (raw input), which do not take
//! them from Windows. Its settings are only read: both may act on a swipe,
//! and it is the user who says in Windows that it should not.

use std::collections::HashMap;

use paw_core::gestures::{Assigned, Contact, Direction, Doer, Recogniser, Swipe};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDP_BUTTON_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidP_GetButtonCaps, HidP_GetUsageValue,
    HidP_GetUsages, HidP_GetValueCaps, HidP_Input, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{HANDLE, LPARAM, WAIT_OBJECT_0};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, REG_SAM_FLAGS, RRF_RT_REG_DWORD, RegGetValueW, RegNotifyChangeKeyValue,
    RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, Result, w};

/// HID usage pages, and the usages on them.
const GENERIC: u16 = 0x01;
const X: u16 = 0x30;
const Y: u16 = 0x31;
const DIGITIZER: u16 = 0x0D;
const TOUCHPAD: u16 = 0x05;
const TIP: u16 = 0x42;
const CONFIDENCE: u16 = 0x47;
const CONTACT_ID: u16 = 0x51;
const CONTACT_COUNT: u16 = 0x54;

/// Where Windows keeps the touchpad's settings.
const SETTINGS: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\PrecisionTouchPad");

/// Calls `swiped` with every step of a swipe, and `changed` when a touchpad
/// came or went or its settings in Windows were written, from a thread of
/// its own, for the life of the process.
pub fn watch(
    swiped: impl Fn(Swipe) + Send + 'static,
    changed: impl Fn() + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("paw-touchpad".into())
        .spawn(move || {
            if let Err(err) = watch_loop(&swiped, &changed) {
                log::warn!("not listening to the touchpad: {err}");
            }
        })?;
    Ok(())
}

fn watch_loop(swiped: &dyn Fn(Swipe), changed: &dyn Fn()) -> Result<()> {
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("Message"),
            None,
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )?;
        let touchpads = RAWINPUTDEVICE {
            usUsagePage: DIGITIZER,
            usUsage: TOUCHPAD,
            // Whatever window is in front.
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: window,
        };
        RegisterRawInputDevices(&[touchpads], size_of::<RAWINPUTDEVICE>() as u32)?;

        let written = CreateEventW(None, false, false, None)?;
        let key = open_settings();
        let arm = |key: HKEY| {
            let what = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME;
            RegNotifyChangeKeyValue(key, false, what, Some(written), true).ok()
        };
        if let Some(key) = key {
            arm(key)?;
        }
        let mut pads: HashMap<isize, Option<Pad>> = HashMap::new();
        loop {
            let woke = MsgWaitForMultipleObjects(Some(&[written]), false, INFINITE, QS_ALLINPUT);
            if woke == WAIT_OBJECT_0
                && let Some(key) = key
            {
                arm(key)?;
                changed();
            }
            let mut msg = MSG::default();
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                match msg.message {
                    WM_QUIT => return Ok(()),
                    WM_INPUT => read(msg.lParam, &mut pads, swiped),
                    // Its number may go to another device.
                    WM_INPUT_DEVICE_CHANGE => {
                        let gone = pads.remove(&msg.lParam.0).flatten();
                        if let Some(end) = gone.and_then(|mut pad| pad.recogniser.stop()) {
                            swiped(end);
                        }
                        changed();
                    }
                    _ => {}
                }
                // Lets go of the input, too.
                DispatchMessageW(&msg);
            }
        }
    }
}

fn read(input: LPARAM, pads: &mut HashMap<isize, Option<Pad>>, swiped: &dyn Fn(Swipe)) {
    let input = HRAWINPUT(input.0 as _);
    let header = size_of::<RAWINPUTHEADER>();
    let mut size = 0;
    unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, header as u32) };
    // Aligned for RAWINPUT.
    let mut data = vec![0u64; (size as usize).div_ceil(8)];
    let got = unsafe {
        let to = data.as_mut_ptr().cast();
        GetRawInputData(input, RID_INPUT, Some(to), &mut size, header as u32)
    };
    if got == u32::MAX || (got as usize) < header {
        return;
    }
    let head = unsafe { *data.as_ptr().cast::<RAWINPUTHEADER>() };
    if head.dwType != RIM_TYPEHID.0 {
        return;
    }
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), got as usize) };
    // RAWHID: a report's size, how many, the reports.
    let Some((sizes, reports)) = bytes[header..].split_at_mut_checked(8) else {
        return;
    };
    let size = u32::from_ne_bytes([sizes[0], sizes[1], sizes[2], sizes[3]]) as usize;
    let pad = pads
        .entry(head.hDevice.0 as isize)
        .or_insert_with(|| Pad::new(layout(head.hDevice)?));
    let Some(pad) = pad.as_mut().filter(|_| size > 0) else {
        return;
    };
    for report in reports.chunks_exact_mut(size) {
        pad.report(report).into_iter().for_each(swiped);
    }
}

/// What a device's reports look like, as Windows has parsed it.
fn layout(device: HANDLE) -> Option<Vec<u64>> {
    unsafe {
        let mut size = 0;
        GetRawInputDeviceInfoW(Some(device), RIDI_PREPARSEDDATA, None, &mut size);
        let mut parsed = vec![0u64; size as usize / 8 + 1];
        let to = parsed.as_mut_ptr().cast();
        let got = GetRawInputDeviceInfoW(Some(device), RIDI_PREPARSEDDATA, Some(to), &mut size);
        (got != u32::MAX && got > 0).then_some(parsed)
    }
}

/// One of a finger's two coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Axis {
    min: i32,
    bits: u16,
    /// Millimetres in a step.
    step: f64,
}

impl Axis {
    fn new(caps: &HIDP_VALUE_CAPS) -> Self {
        // Centimetres or inches, by a power of ten (a signed nibble).
        let unit = match caps.Units {
            0x11 => 10.,
            0x13 => 25.4,
            _ => 0.,
        };
        let exp = (caps.UnitsExp & 0xF) as i32;
        let exp = if exp > 7 { exp - 16 } else { exp };
        let long = f64::from(caps.PhysicalMax) - f64::from(caps.PhysicalMin);
        let size = long * unit * 10f64.powi(exp);
        // Some tell no size, or nonsense: about what touchpads are.
        let size = if (20. ..=400.).contains(&size) {
            size
        } else {
            100.
        };
        let steps = f64::from(caps.LogicalMax) - f64::from(caps.LogicalMin);
        Self {
            min: caps.LogicalMin,
            bits: caps.BitSize,
            step: size / steps.max(1.),
        }
    }

    fn millimetres(&self, raw: u32) -> f64 {
        let value = match self.bits {
            bits @ 1..32 if self.min < 0 => {
                let unused = 32 - u32::from(bits);
                ((raw << unused) as i32) >> unused
            }
            _ => raw as i32,
        };
        (f64::from(value) - f64::from(self.min)) * self.step
    }
}

/// A place for a finger in a report.
struct Slot {
    collection: u16,
    x: Axis,
    y: Axis,
    /// It tells a finger from a palm.
    confidence: bool,
}

struct Pad {
    layout: Vec<u64>,
    slots: Vec<Slot>,
    /// Fingers of this frame still to come, in the next reports.
    awaited: usize,
    frame: Vec<Contact>,
    recogniser: Recogniser,
}

impl Pad {
    fn new(layout: Vec<u64>) -> Option<Self> {
        let parsed = PHIDP_PREPARSED_DATA(layout.as_ptr() as _);
        let mut values = vec![HIDP_VALUE_CAPS::default(); 256];
        let mut buttons = vec![HIDP_BUTTON_CAPS::default(); 256];
        unsafe {
            let mut len = values.len() as u16;
            let got = HidP_GetValueCaps(HidP_Input, values.as_mut_ptr(), &mut len, parsed);
            values.truncate(if got == HIDP_STATUS_SUCCESS { len } else { 0 }.into());
            let mut len = buttons.len() as u16;
            let got = HidP_GetButtonCaps(HidP_Input, buttons.as_mut_ptr(), &mut len, parsed);
            buttons.truncate(if got == HIDP_STATUS_SUCCESS { len } else { 0 }.into());
        }
        let value = |collection: u16, page: u16, usage: u16| {
            values.iter().find(|v| {
                // SAFETY: both are as long and begin with the (first) usage.
                let first = unsafe { v.Anonymous.NotRange.Usage };
                (v.LinkCollection, v.UsagePage, first) == (collection, page, usage)
            })
        };
        let confidence = |collection: u16| {
            buttons.iter().any(|b| {
                // SAFETY: as above.
                let (first, last) =
                    unsafe { (b.Anonymous.Range.UsageMin, b.Anonymous.Range.UsageMax) };
                let last = if b.IsRange { last } else { first };
                (b.LinkCollection, b.UsagePage) == (collection, DIGITIZER)
                    && (first..=last).contains(&CONFIDENCE)
            })
        };
        let mut collections: Vec<u16> = values.iter().map(|v| v.LinkCollection).collect();
        collections.sort_unstable();
        collections.dedup();
        let slots: Vec<Slot> = collections
            .into_iter()
            .filter_map(|collection| {
                value(collection, DIGITIZER, CONTACT_ID)?;
                Some(Slot {
                    collection,
                    x: Axis::new(value(collection, GENERIC, X)?),
                    y: Axis::new(value(collection, GENERIC, Y)?),
                    confidence: confidence(collection),
                })
            })
            .collect();
        (!slots.is_empty()).then(|| Self {
            layout,
            slots,
            awaited: 0,
            frame: Vec::new(),
            recogniser: Recogniser::default(),
        })
    }

    fn value(&self, page: u16, collection: Option<u16>, usage: u16, report: &[u8]) -> Option<u32> {
        let parsed = PHIDP_PREPARSED_DATA(self.layout.as_ptr() as _);
        let mut value = 0;
        let to = &mut value;
        let got =
            unsafe { HidP_GetUsageValue(HidP_Input, page, collection, usage, to, parsed, report) };
        (got == HIDP_STATUS_SUCCESS).then_some(value)
    }

    fn contact(&self, slot: &Slot, report: &mut [u8]) -> Option<Contact> {
        let parsed = PHIDP_PREPARSED_DATA(self.layout.as_ptr() as _);
        let collection = Some(slot.collection);
        let mut usages = [0u16; 16];
        let mut len = usages.len() as u32;
        let to = usages.as_mut_ptr();
        let got = unsafe {
            HidP_GetUsages(
                HidP_Input, DIGITIZER, collection, to, &mut len, parsed, report,
            )
        };
        let down = &usages[..if got == HIDP_STATUS_SUCCESS { len } else { 0 } as usize];
        if !down.contains(&TIP) || slot.confidence && !down.contains(&CONFIDENCE) {
            return None;
        }
        let of = |page, usage| self.value(page, collection, usage, report);
        Some(Contact {
            id: of(DIGITIZER, CONTACT_ID)?,
            x: slot.x.millimetres(of(GENERIC, X)?),
            y: slot.y.millimetres(of(GENERIC, Y)?),
        })
    }

    /// A report has all the fingers, or the first so many: the rest follow
    /// in others, which count none.
    fn report(&mut self, report: &mut [u8]) -> Vec<Swipe> {
        let Some(count) = self.value(DIGITIZER, None, CONTACT_COUNT, report) else {
            return Vec::new();
        };
        if count > 0 || self.awaited == 0 {
            self.frame.clear();
            self.awaited = count as usize;
        }
        let here = self.awaited.min(self.slots.len());
        for slot in 0..here {
            let contact = self.contact(&self.slots[slot], report);
            self.frame.extend(contact);
        }
        self.awaited -= here;
        if self.awaited > 0 {
            return Vec::new();
        }
        self.recogniser.frame(&std::mem::take(&mut self.frame))
    }
}

fn open_settings() -> Option<HKEY> {
    let mut key = HKEY::default();
    let access = REG_SAM_FLAGS(KEY_NOTIFY.0);
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, SETTINGS, None, access, &mut key) }
        .ok()
        .ok()?;
    Some(key)
}

/// A setting of the user's, or of the machine.
fn setting(name: &str) -> Option<u32> {
    let name = HSTRING::from(name);
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .into_iter()
        .find_map(|root| {
            let (mut value, mut size) = (0u32, 4u32);
            let to = Some((&raw mut value).cast());
            let kind = RRF_RT_REG_DWORD;
            unsafe { RegGetValueW(root, SETTINGS, &name, kind, None, to, Some(&mut size)) }
                .ok()
                .ok()?;
            Some(value)
        })
}

fn is_touchpad(device: HANDLE) -> bool {
    let mut info = RID_DEVICE_INFO {
        cbSize: size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = info.cbSize;
    let to = Some((&raw mut info).cast());
    let got = unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_DEVICEINFO, to, &mut size) };
    // SAFETY: a HID device's, as its type says.
    got != u32::MAX && info.dwType == RIM_TYPEHID && {
        let hid = unsafe { info.Anonymous.hid };
        (hid.usUsagePage, hid.usUsage) == (DIGITIZER, TOUCHPAD)
    }
}

fn touchpads() -> Vec<HANDLE> {
    let size = size_of::<RAWINPUTDEVICELIST>() as u32;
    let mut count = 0;
    unsafe { GetRawInputDeviceList(None, &mut count, size) };
    // Some may come meanwhile.
    count += 8;
    let mut all = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let n = unsafe { GetRawInputDeviceList(Some(all.as_mut_ptr()), &mut count, size) };
    all.truncate(if n == u32::MAX { 0 } else { n as usize });
    (all.iter().map(|d| d.hDevice))
        .filter(|d| is_touchpad(*d))
        .collect()
}

pub fn present() -> bool {
    !touchpads().is_empty()
}

/// What Windows' settings give swipes, those with nothing left out; None
/// without a precision touchpad. Task View and Show Desktop are Explorer's:
/// without it they are ours to do.
pub fn assigned() -> Option<Vec<Assigned>> {
    present().then(|| assigned_by(setting, explorer_runs()))
}

/// Explorer has the taskbar, not PawShell, which may be another process
/// than this one.
fn explorer_runs() -> bool {
    let mut pid = 0;
    let Ok(taskbar) = (unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }) else {
        return false;
    };
    unsafe { GetWindowThreadProcessId(taskbar, Some(&mut pid)) };
    let program = crate::process_image_path(pid);
    program.is_some_and(|p| {
        p.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
    })
}

fn assigned_by(setting: impl Fn(&str) -> Option<u32>, explorer: bool) -> Vec<Assigned> {
    use Direction::{Down, Left, Right, Up};
    /// Each direction's own action is set.
    const CUSTOM: u32 = 0xFFFF;
    let mut all = Vec::new();
    // By default three fingers switch apps sideways, four desktops.
    for (fingers, word, sideways) in [(3, "Three", 1), (4, "Four", 4)] {
        let kind = setting(&format!("{word}FingerSlideEnabled"));
        let kind = kind.unwrap_or(if fingers == 3 { 1 } else { 2 });
        for direction in Direction::ALL {
            let name = match direction {
                Left => "Left",
                Up => "Up",
                Right => "Right",
                Down => "Down",
            };
            let action = match (kind, direction) {
                (1 | 2, Up) => 2,
                (1 | 2, Down) => 3,
                (1, _) => 1,
                (2, _) => 4,
                (3, Up) => 16,
                (3, Down) => 17,
                (3, Left) => 14,
                (3, Right) => 15,
                (CUSTOM, _) => {
                    let set = setting(&format!("{word}Finger{name}"));
                    set.unwrap_or(match direction {
                        Up => 2,
                        Down => 3,
                        _ => sideways,
                    })
                }
                _ => 0,
            };
            let Some(label) = label(action) else {
                continue;
            };
            let by = match action {
                2 if !explorer => Doer::Overview,
                3 if !explorer => Doer::Desktop,
                _ => Doer::Platform,
            };
            all.push(Assigned {
                fingers,
                direction,
                by,
                label: label.into(),
            });
        }
    }
    all
}

/// An action's name, as Windows' settings have it; None: nothing.
fn label(action: u32) -> Option<&'static str> {
    Some(match action {
        0 => return None,
        1 => "Switch Apps",
        2 => "Task View",
        3 => "Show Desktop",
        4 => "Switch Desktops",
        5 => "Hide Other Apps",
        6 => "Create Desktop",
        7 => "Remove Desktop",
        8 => "Forward",
        9 => "Back",
        10 => "Snap Left",
        11 => "Maximize Window",
        12 => "Snap Right",
        13 => "Minimize Window",
        14 | 15 => "Change Track",
        16 => "Volume Up",
        17 => "Volume Down",
        18 => "Mute",
        0xFFFF => "Shortcut",
        _ => "Action",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDP_CAPS, HidP_GetCaps, HidP_SetUsageValue, HidP_SetUsages,
    };

    /// What this machine's settings give swipes.
    #[test]
    #[ignore]
    fn tells() {
        println!("{:#?}", assigned());
    }

    fn told(settings: &[(&str, u32)], explorer: bool) -> Vec<String> {
        let setting = |name: &str| settings.iter().find(|s| s.0 == name).map(|s| s.1);
        assigned_by(setting, explorer)
            .iter()
            .map(|a| {
                let (n, to) = (a.fingers, a.direction.name());
                format!("{n} {to} {:?} {}", a.by, a.label)
            })
            .collect()
    }

    #[test]
    fn settings_as_they_come() {
        assert_eq!(
            told(&[], false),
            [
                "3 left Platform Switch Apps",
                "3 up Overview Task View",
                "3 right Platform Switch Apps",
                "3 down Desktop Show Desktop",
                "4 left Platform Switch Desktops",
                "4 up Overview Task View",
                "4 right Platform Switch Desktops",
                "4 down Desktop Show Desktop",
            ]
        );
        let with_explorer = told(&[], true);
        assert!(with_explorer.iter().all(|a| a.contains("Platform")));
    }

    #[test]
    fn settings_of_the_users() {
        let settings = [
            ("ThreeFingerSlideEnabled", 0xFFFF),
            ("ThreeFingerLeft", 0),
            ("ThreeFingerUp", 18),
            ("FourFingerSlideEnabled", 0),
        ];
        assert_eq!(
            told(&settings, false),
            [
                "3 up Platform Mute",
                "3 right Platform Switch Apps",
                "3 down Desktop Show Desktop",
            ]
        );
    }

    #[test]
    fn sizes() {
        let mut caps = HIDP_VALUE_CAPS {
            Units: 0x11,
            UnitsExp: 0xE,
            PhysicalMax: 1600,
            LogicalMin: -4000,
            LogicalMax: 4000,
            BitSize: 16,
            ..Default::default()
        };
        // 16 cm.
        let axis = Axis::new(&caps);
        assert!((axis.millimetres(0) - 80.).abs() < 0.01);
        assert!(axis.millimetres(-4000i16 as u16 as u32).abs() < 0.01);
        caps.PhysicalMax = 0;
        assert!((Axis::new(&caps).step * 8000. - 100.).abs() < 0.01);
    }

    /// Reports made up for the touchpads of this machine, as they would
    /// send them: three fingers up. Nothing to do without one.
    #[test]
    fn a_swipe_in_reports() {
        for device in touchpads() {
            let layout = layout(device).expect("what its reports look like");
            let mut pad = Pad::new(layout.clone()).expect("places for fingers");
            let parsed = PHIDP_PREPARSED_DATA(layout.as_ptr() as _);
            let mut caps = HIDP_CAPS::default();
            let _ = unsafe { HidP_GetCaps(parsed, &mut caps) };
            let mut values = vec![HIDP_VALUE_CAPS::default(); 256];
            let mut len = 256;
            let _ = unsafe { HidP_GetValueCaps(HidP_Input, values.as_mut_ptr(), &mut len, parsed) };
            // SAFETY: as in `Pad::new`.
            let counts =
                |v: &&HIDP_VALUE_CAPS| unsafe { v.Anonymous.NotRange.Usage } == CONTACT_COUNT;
            let id = values.iter().find(counts).expect("a count").ReportID;
            let per_report = pad.slots.len();
            println!("{per_report} fingers in a report, {:?}", pad.slots[0].x);

            let mut made = Vec::new();
            for step in 0..=15 {
                // The last frame lifts them.
                let lifted = step == 15;
                for (n, fingers) in [0u32, 1, 2].chunks(per_report).enumerate() {
                    let mut report = vec![0u8; caps.InputReportByteLength.into()];
                    report[0] = id;
                    let mut set = |page, collection, usage, value| {
                        let report = &mut report;
                        let set = unsafe {
                            HidP_SetUsageValue(
                                HidP_Input, page, collection, usage, value, parsed, report,
                            )
                        };
                        assert_eq!(set, HIDP_STATUS_SUCCESS);
                    };
                    set(DIGITIZER, None, CONTACT_COUNT, if n == 0 { 3 } else { 0 });
                    for (slot, finger) in pad.slots.iter().zip(fingers) {
                        let at = |axis: &Axis, mm: f64| (mm / axis.step) as i32 + axis.min;
                        let masked = |axis: &Axis, v: i32| {
                            v as u32 & (u32::MAX >> (32 - u32::from(axis.bits)))
                        };
                        let x = at(&slot.x, 20. + 15. * f64::from(*finger));
                        let y = at(&slot.y, 60. - f64::from(step));
                        let collection = Some(slot.collection);
                        set(DIGITIZER, collection, CONTACT_ID, *finger);
                        set(GENERIC, collection, X, masked(&slot.x, x));
                        set(GENERIC, collection, Y, masked(&slot.y, y));
                    }
                    for (slot, _) in pad.slots.iter().zip(fingers) {
                        let mut down = vec![CONFIDENCE, TIP];
                        down.retain(|u| match *u {
                            TIP => !lifted,
                            _ => slot.confidence,
                        });
                        if down.is_empty() {
                            continue;
                        }
                        let mut len = down.len() as u32;
                        let set = unsafe {
                            let to = down.as_mut_ptr();
                            let collection = Some(slot.collection);
                            HidP_SetUsages(
                                HidP_Input, DIGITIZER, collection, to, &mut len, parsed, &report,
                            )
                        };
                        assert_eq!(set, HIDP_STATUS_SUCCESS);
                    }
                    made.extend(pad.report(&mut report));
                }
            }
            assert_eq!(made.first(), Some(&Swipe::Begin { fingers: 3 }));
            let end = Swipe::End {
                fingers: 3,
                cancelled: false,
            };
            assert_eq!(made.last(), Some(&end));
            let (x, y) = made.iter().fold((0., 0.), |(x, y), s| match s {
                Swipe::Update { dx, dy, .. } => (x + dx, y + dy),
                _ => (x, y),
            });
            // 14 mm up.
            assert!(x.abs() < 1. && (y + 551.).abs() < 10., "{x} {y}");
        }
    }

    /// What swipes on this machine's touchpad make, for a while.
    #[test]
    #[ignore]
    fn listens() {
        watch(|s| println!("{s:?}"), || println!("changed")).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}
