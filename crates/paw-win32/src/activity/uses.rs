//! Which programs use the microphone, the camera, and Windows' way of
//! taking pictures of the screen, now; for the activity monitor.
//!
//! The privacy settings' own record of it (`ConsentStore` in the registry)
//! is of no use: Windows 11 has moved it to a database only administrators
//! read. So those who serve such programs are asked:
//!
//! - the microphone: the audio sessions of the recording devices;
//! - the camera: Media Foundation's monitor of them, which calls us;
//! - the screen: Windows.Graphics.Capture has a service, which has an object
//!   of a certain kind open for each that takes pictures, and only then. It
//!   does not say whose; the programs that could have its library loaded.
//!   Windows tells nobody of those who copy the screen with GDI or Desktop
//!   Duplication, and they are not shown.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use paw_core::activity::{Deed, Party, is_trusted};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSensorActivitiesReport, IMFSensorActivitiesReportCallback,
    IMFSensorActivitiesReportCallback_Impl, IMFSensorActivityMonitor, MF_VERSION,
    MFCreateSensorActivityMonitor, MFSTARTUP_LITE, MFStartup,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, MODULEENTRY32W, Module32FirstW, Module32NextW, TH32CS_SNAPMODULE,
};
use windows::Win32::System::Services::{
    ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
    QueryServiceStatusEx, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_MANAGER_ENUMERATE_SERVICE, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_STATE_ALL,
    SERVICE_STATUS_PROCESS, SERVICE_WIN32,
};
use windows::core::{Interface, Result, implement};

use super::tell;

/// How often it is looked who does.
const TICK: Duration = Duration::from_secs(1);
/// Recording devices come and go.
const DEVICES: Duration = Duration::from_secs(15);
/// How often the capture service is looked at, and while it runs.
const IDLE: Duration = Duration::from_millis(250);
const QUICK: Duration = Duration::from_millis(50);
/// What the service has for each that takes pictures, as long as it does.
const SESSION: &str = "Composition";
/// What those have loaded.
const LIBRARY: &str = "GraphicsCapture.dll";
/// Who has room for pictures is looked at so often while nobody takes any.
const ROOM: Duration = Duration::from_secs(3);
/// Another program may join in taking pictures.
const TAKERS: Duration = Duration::from_secs(5);

/// Looks from now on.
pub(super) fn watch() {
    if let Err(err) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
        log::warn!("activity: {err}");
        return;
    }
    // It tells until it is dropped.
    let camera = watch_camera();
    if let Err(err) = &camera {
        log::warn!("activity: the camera: {err}");
    }
    let mut microphones: Vec<IAudioSessionManager2> = Vec::new();
    let mut listed: Option<Instant> = None;
    let mut recording: Vec<Party> = Vec::new();
    loop {
        if listed.is_none_or(|at| at.elapsed() > DEVICES) {
            microphones = recorders().unwrap_or_else(|err| {
                log::warn!("activity: the microphones: {err}");
                Vec::new()
            });
            listed = Some(Instant::now());
        }
        let now: HashSet<u32> = microphones.iter().flat_map(recorded_by).collect();
        recording.retain(|who| now.contains(&who.pid));
        for pid in now {
            if !recording.iter().any(|who| who.pid == pid) {
                recording.push(crate::process::party(pid));
            }
        }
        for who in &recording {
            tell(who.clone(), Deed::Microphone);
        }

        if let Ok(camera) = &camera {
            for who in camera.users.lock().unwrap().iter() {
                tell(who.clone(), Deed::Camera);
            }
        }
        std::thread::sleep(TICK);
    }
}

fn recorders() -> Result<Vec<IAudioSessionManager2>> {
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = all.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let device = |i| devices.Item(i)?.Activate(CLSCTX_ALL, None);
        Ok((0..devices.GetCount()?)
            .filter_map(|i| device(i).ok())
            .collect())
    }
}

/// The processes that record from a device now.
fn recorded_by(device: &IAudioSessionManager2) -> Vec<u32> {
    let read = || -> Result<Vec<u32>> {
        let mut by = Vec::new();
        unsafe {
            let sessions = device.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let session: IAudioSessionControl2 = sessions.GetSession(i)?.cast()?;
                if session.GetState()? == AudioSessionStateActive {
                    by.push(session.GetProcessId()?);
                }
            }
        }
        by.retain(|pid| *pid != 0);
        Ok(by)
    };
    read().unwrap_or_default()
}

/// The camera's monitor, and those it said use one.
struct Camera {
    users: std::sync::Arc<Mutex<Vec<Party>>>,
    _monitor: IMFSensorActivityMonitor,
}

#[implement(IMFSensorActivitiesReportCallback)]
struct CameraCallback(std::sync::Arc<Mutex<Vec<Party>>>);

impl IMFSensorActivitiesReportCallback_Impl for CameraCallback_Impl {
    fn OnActivitiesReport(
        &self,
        report: windows::core::Ref<IMFSensorActivitiesReport>,
    ) -> Result<()> {
        let mut users = Vec::new();
        unsafe {
            let report = report.ok()?;
            for camera in 0..report.GetCount()? {
                let camera = report.GetActivityReport(camera)?;
                for process in 0..camera.GetProcessCount()? {
                    let process = camera.GetProcessActivity(process)?;
                    if process.GetStreamingState()?.as_bool() {
                        users.push(process.GetProcessId()?);
                    }
                }
            }
        }
        users.sort_unstable();
        users.dedup();
        let users: Vec<Party> = users.into_iter().map(crate::process::party).collect();
        // Here too: it may be over before the next look.
        for who in &users {
            tell(who.clone(), Deed::Camera);
        }
        *self.0.lock().unwrap() = users;
        Ok(())
    }
}

fn watch_camera() -> Result<Camera> {
    let users = std::sync::Arc::new(Mutex::new(Vec::new()));
    let callback: IMFSensorActivitiesReportCallback = CameraCallback(users.clone()).into();
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
        let monitor = MFCreateSensorActivityMonitor(&callback)?;
        monitor.Start()?;
        Ok(Camera {
            users,
            _monitor: monitor,
        })
    }
}

/// The service behind Windows.Graphics.Capture. Each user has one of their
/// own, `CaptureService_` and a number.
fn capture_service() -> Result<SC_HANDLE> {
    unsafe {
        let access = SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE;
        let manager = OpenSCManagerW(None, None, access)?;
        let (mut needed, mut count) = (0u32, 0u32);
        // Aligned for the structures at its start.
        let mut buffer: Vec<u64> = Vec::new();
        for _ in 0..4 {
            let bytes: &mut [u8] = std::slice::from_raw_parts_mut(
                buffer.as_mut_ptr().cast(),
                size_of_val(buffer.as_slice()),
            );
            let listed = EnumServicesStatusExW(
                manager,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                (!bytes.is_empty()).then_some(bytes),
                &mut needed,
                &mut count,
                None,
                None,
            );
            if listed.is_ok() {
                break;
            }
            count = 0;
            buffer = vec![0; buffer.len() + needed as usize / 8 + 1024];
        }
        let first = buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>();
        let all = std::slice::from_raw_parts(first, count as usize);
        let name = (all.iter().map(|service| service.lpServiceName))
            .find(|name| {
                name.to_string()
                    .is_ok_and(|n| n.starts_with("CaptureService_"))
            })
            .ok_or_else(|| windows::core::Error::new(windows::core::HRESULT(-1), "none"))?;
        OpenServiceW(manager, name, SERVICE_QUERY_STATUS)
    }
}

/// The process of the service while it runs.
fn process_of(service: SC_HANDLE) -> Option<u32> {
    let mut status = [0u8; size_of::<SERVICE_STATUS_PROCESS>()];
    let mut needed = 0u32;
    let info = Some(status.as_mut_slice());
    unsafe { QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, info, &mut needed) }.ok()?;
    // SAFETY: the system wrote one, plain numbers.
    let status = unsafe {
        status
            .as_ptr()
            .cast::<SERVICE_STATUS_PROCESS>()
            .read_unaligned()
    };
    (status.dwProcessId != 0).then_some(status.dwProcessId)
}

/// Looks from now on who takes pictures of the screen.
pub(super) fn watch_screen() {
    let service = match capture_service() {
        Ok(service) => service,
        Err(err) => {
            log::warn!("activity: the capture service: {err}");
            return;
        }
    };
    let mut takers: Option<(Instant, Option<Party>)> = None;
    let mut told: Option<Instant> = None;
    let mut before: Option<(Instant, Room)> = None;
    loop {
        let process = process_of(service);
        // It runs for those too who only hold it ready (Discord): it has one
        // such object for each that takes pictures. Not known: it may be.
        let taken = |pid| super::handles::count(pid, SESSION) != Some(0);
        let is_taken = || process.is_some_and(taken);
        if process.is_none() {
            (takers, told, before) = (None, None, None);
        } else if !is_taken() {
            (takers, told) = (None, None);
            if before.as_ref().is_none_or(|(at, _)| at.elapsed() >= ROOM) {
                let room = room();
                // Not if one began meanwhile.
                before = (!is_taken()).then(|| (Instant::now(), room));
            }
        } else if told.is_none_or(|at| at.elapsed() >= TICK) {
            let known = takers.take().filter(|(at, _)| at.elapsed() < TAKERS);
            let (at, who) = known.unwrap_or_else(|| {
                let before = before.as_ref().map(|(_, room)| room);
                (Instant::now(), picture_taker(before, is_taken))
            });
            if let Some(who) = &who {
                tell(who.clone(), Deed::Look);
            }
            (takers, told) = (Some((at, who)), Some(Instant::now()));
        }
        // A screenshot is over soon, but the service must start first.
        std::thread::sleep(match process {
            Some(_) => QUICK,
            None => IDLE,
        });
    }
}

/// How many pictures each process of the session has room for.
type Room = HashMap<u32, usize>;

fn room() -> Room {
    let count = |pid| super::handles::count(pid, "DxgkCompositionObject").map(|n| (pid, n));
    let all = crate::process::in_our_session();
    all.into_iter().filter_map(count).collect()
}

/// Who takes pictures of the screen now, going by who made room for them
/// since `before`, when nobody did. Of several that could, each is named:
/// "Discord or Google Chrome". None when it is but ourselves.
fn picture_taker(before: Option<&Room>, still: impl Fn() -> bool) -> Option<Party> {
    let now = room();
    let made = |pid: &u32| {
        let had = before.and_then(|b| b.get(pid)).copied();
        now[pid] > had.unwrap_or(0)
    };
    // At once: a tool that takes one picture ends soon.
    let makers: Vec<Party> = (now.keys().copied())
        .filter(|pid| before.is_some() && made(pid))
        .filter(|pid| has_module(*pid, LIBRARY))
        .map(crate::process::party)
        .collect();
    if !makers.is_empty() {
        return one_of(makers);
    }
    let able: Vec<Party> = (now.iter().filter(|(_, room)| **room > 0))
        .filter(|(pid, _)| has_module(**pid, LIBRARY))
        .map(|(pid, _)| crate::process::party(*pid))
        .collect();
    // Those left are not it, if it has ended and gone meanwhile.
    if !still() {
        return Some(Party::default());
    }
    one_of(able)
}

fn one_of(able: Vec<Party>) -> Option<Party> {
    if able.is_empty() {
        return Some(Party::default());
    }
    let mut others: Vec<Party> = Vec::new();
    for who in able.into_iter().filter(|who| !is_trusted(who)) {
        // Processes of one app.
        let same = |o: &Party| o.program == who.program;
        if !others.iter().any(same) {
            others.push(who);
        }
    }
    if others.len() < 2 {
        return others.pop();
    }
    let mut names: Vec<String> = (others.iter())
        .map(|who| match &who.program {
            Some(program) => crate::process::app_display_name(program),
            None => who.name.clone(),
        })
        .collect();
    names.sort_by_key(|name| name.to_lowercase());
    names.dedup();
    let last = names.pop().unwrap_or_default();
    let name = match names.is_empty() {
        true => last,
        false => format!("{} or {last}", names.join(", ")),
    };
    Some(Party {
        name,
        ..Party::default()
    })
}

fn has_module(pid: u32, module: &str) -> bool {
    unsafe {
        // Not of programs run as administrator, nor of protected ones.
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid) else {
            return false;
        };
        let mut entry = MODULEENTRY32W {
            dwSize: size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut more = Module32FirstW(snapshot, &mut entry).is_ok();
        while more && !found {
            found = crate::from_wide(&entry.szModule).eq_ignore_ascii_case(module);
            more = Module32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_are_all_named() {
        let who = |program: &str| Party {
            pid: 4_000_100,
            program: Some(program.into()),
            name: program.into(),
            ..Party::default()
        };
        assert_eq!(one_of(Vec::new()), Some(Party::default()));
        let one = who("discord");
        assert_eq!(one_of(vec![one.clone(), one.clone()]), Some(one.clone()));
        let two = one_of(vec![one, who("paw-browser")]).unwrap();
        assert_eq!(two.name, "Discord or Paw-browser");
        assert_eq!(two.pid, 0);
    }

    #[test]
    fn sees_what_is_loaded() {
        assert!(has_module(std::process::id(), "KERNEL32.dll"));
        assert!(!has_module(std::process::id(), "none.dll"));
    }
}
