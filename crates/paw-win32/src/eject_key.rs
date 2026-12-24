//! The Eject key some keyboards have. Windows has no use for it: it makes no
//! key press and no command of it, so it is read from the keyboard's reports
//! (raw input). Those of the main keys Windows keeps to itself: a keyboard
//! that has Eject among them, not with the volume keys, stays unheard.

use std::cell::Cell;

use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDP_STATUS_SUCCESS, HidP_GetUsages, HidP_Input, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE, LPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetLogicalDrives, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::IOCTL_STORAGE_EJECT_MEDIA;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result, w};

/// The HID usage page of volume, player and suchlike keys.
const CONSUMER: u16 = 0x0C;
const EJECT: u16 = 0xB8;
const DRIVE_CDROM: u32 = 5;

/// Has this thread told of such keys: pass its messages to [`message`].
pub(crate) fn listen() -> Result<()> {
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
        let keys = RAWINPUTDEVICE {
            usUsagePage: CONSUMER,
            usUsage: 1,
            // Whatever window is in front.
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: window,
        };
        RegisterRawInputDevices(&[keys], size_of::<RAWINPUTDEVICE>() as u32)
    }
}

/// Acts on a message of the thread's, if it is the Eject key.
pub(crate) fn message(msg: &MSG) {
    thread_local! {
        static DOWN: Cell<bool> = const { Cell::new(false) };
    }
    if msg.message != WM_INPUT {
        return;
    }
    let down = is_eject(msg.lParam);
    if down && !DOWN.replace(down) {
        // Drives take their time.
        let _ = std::thread::Builder::new()
            .name("paw-eject".into())
            .spawn(eject_discs);
    }
    DOWN.set(down);
}

fn is_eject(input: LPARAM) -> bool {
    // Aligned for RAWINPUT; reports are short.
    let mut data = [0u64; 64];
    let mut size = size_of_val(&data) as u32;
    let header = size_of::<RAWINPUTHEADER>();
    let got = unsafe {
        let to = data.as_mut_ptr().cast();
        let input = HRAWINPUT(input.0 as _);
        GetRawInputData(input, RID_INPUT, Some(to), &mut size, header as u32)
    };
    if got == u32::MAX || (got as usize) < header {
        return false;
    }
    let head = unsafe { *data.as_ptr().cast::<RAWINPUTHEADER>() };
    if head.dwType != RIM_TYPEHID.0 {
        return false;
    }
    let bytes =
        unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), got as usize) };
    // RAWHID: a report's size, how many, the reports.
    let Some((sizes, reports)) = bytes[header..].split_at_mut_checked(8) else {
        return false;
    };
    let size = u32::from_ne_bytes([sizes[0], sizes[1], sizes[2], sizes[3]]) as usize;
    let Some(layout) = layout(head.hDevice).filter(|_| size > 0) else {
        return false;
    };
    reports
        .chunks_exact_mut(size)
        .any(|report| has_eject(&layout, report))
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

fn has_eject(layout: &[u64], report: &mut [u8]) -> bool {
    let mut usages = [0u16; 16];
    let mut len = usages.len() as u32;
    let layout = PHIDP_PREPARSED_DATA(layout.as_ptr() as _);
    let to = usages.as_mut_ptr();
    let got = unsafe { HidP_GetUsages(HidP_Input, CONSUMER, None, to, &mut len, layout, report) };
    got == HIDP_STATUS_SUCCESS && usages[..len as usize].contains(&EJECT)
}

/// Opens every optical drive. Mounted disc images stay: they take the order
/// and do nothing.
fn eject_discs() {
    let drives = unsafe { GetLogicalDrives() };
    for n in (0..26u8).filter(|n| drives & (1 << n) != 0) {
        let letter = char::from(b'A' + n);
        let root = HSTRING::from(format!("{letter}:\\"));
        if unsafe { GetDriveTypeW(&root) } == DRIVE_CDROM
            && let Err(err) = eject(letter)
        {
            log::warn!("ejecting {letter}: {err}");
        }
    }
}

fn eject(letter: char) -> Result<()> {
    unsafe {
        let drive = CreateFileW(
            &HSTRING::from(format!(r"\\.\{letter}:")),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )?;
        let code = IOCTL_STORAGE_EJECT_MEDIA;
        let done = DeviceIoControl(drive, code, None, 0, None, 0, Some(&mut 0), None);
        let _ = CloseHandle(drive);
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Devices::HumanInterfaceDevice::{HIDP_CAPS, HidP_GetCaps, HidP_SetUsages};

    /// Reports made up for the keyboards of this machine, as they would send
    /// them; nothing to do without any that could.
    #[test]
    fn finds_the_key_in_reports() {
        let size = size_of::<RAWINPUTDEVICELIST>() as u32;
        let mut count = 64;
        let mut all = vec![RAWINPUTDEVICELIST::default(); 64];
        let n = unsafe { GetRawInputDeviceList(Some(all.as_mut_ptr()), &mut count, size) };
        all.truncate(if n == u32::MAX { 0 } else { n as usize });
        let mut able = 0;
        for device in all.iter().filter(|d| d.dwType == RIM_TYPEHID) {
            let Some(layout) = layout(device.hDevice) else {
                continue;
            };
            let parsed = PHIDP_PREPARSED_DATA(layout.as_ptr() as _);
            let mut caps = HIDP_CAPS::default();
            let _ = unsafe { HidP_GetCaps(parsed, &mut caps) };
            for (id, key) in (0..=16u8).flat_map(|id| [(id, EJECT), (id, 0xE9)]) {
                let mut report = vec![0u8; caps.InputReportByteLength.into()];
                let Some(first) = report.first_mut() else {
                    continue;
                };
                *first = id;
                let (mut usage, mut len) = (key, 1);
                let made = unsafe {
                    let usage = &mut usage;
                    HidP_SetUsages(
                        HidP_Input,
                        CONSUMER,
                        None,
                        usage,
                        &mut len,
                        parsed,
                        &mut report,
                    )
                };
                if made == HIDP_STATUS_SUCCESS {
                    able += 1;
                    assert_eq!(has_eject(&layout, &mut report), key == EJECT);
                }
            }
        }
        println!("{able} reports");
    }

    /// Opens the drives of this machine.
    #[test]
    #[ignore]
    fn opens_drives() {
        eject_discs();
    }
}
