//! Moving windows between virtual desktops.
//!
//! The documented `IVirtualDesktopManager::MoveWindowToDesktop` refuses the
//! windows of other programs. The immersive shell's own interface takes
//! any, but it is not documented, and gets a new identifier when it
//! changes. So it is only used if it is one known here, and tells the same
//! desktops as the registry does; else windows are not moved, and
//! [`possible`] says so.
//!
//! - `IVirtualDesktopManagerInternal`: after IUnknown `GetCount(int*)`,
//!   `MoveViewToDesktop(IApplicationView*, IVirtualDesktop*)`, two more,
//!   `GetDesktops(IObjectArray**)`.
//! - `IVirtualDesktop`: `IsViewVisible`, `GetID(GUID*)`.
//! - `IApplicationViewCollection`: three more, then
//!   `GetViewForHwnd(HWND, IApplicationView**)`.

use std::ffi::c_void;
use std::sync::mpsc::{Sender, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, IServiceProvider,
};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const IMMERSIVE_SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
const MANAGER_SERVICE: GUID = GUID::from_u128(0xc5e0cdca_7b6e_41b2_9fc4_d93975cc467b);
/// Windows 11 24H2 and later, and 23H2. Both were tried on the first.
const MANAGERS: [GUID; 2] = [
    GUID::from_u128(0x53f5ca0b_158f_4124_900c_057158060b27),
    GUID::from_u128(0x4970ba3d_fd4e_4647_bea3_d89076ef4b9c),
];
const DESKTOP: GUID = GUID::from_u128(0x3f07f4be_b107_441a_af0f_39d82529072c);
const VIEWS: GUID = GUID::from_u128(0x1841c6d7_4f9d_42c0_af41_8747538f10e5);

/// A method of an interface by its place in the table.
///
/// # Safety
/// `F` must be the type of that method.
unsafe fn method<F: Copy>(object: &IUnknown, slot: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    unsafe {
        let table = *(object.as_raw() as *const *const *const c_void);
        std::mem::transmute_copy(&*table.add(slot))
    }
}

/// An object a call gave out.
fn given(result: HRESULT, object: *mut c_void) -> Result<IUnknown> {
    result.ok()?;
    ensure!(!object.is_null(), "nothing given");
    Ok(unsafe { IUnknown::from_raw(object) })
}

fn service(shell: &IServiceProvider, service: &GUID, id: &GUID) -> Result<IUnknown> {
    let mut found = std::ptr::null_mut();
    let result =
        unsafe { (Interface::vtable(shell).QueryService)(shell.as_raw(), service, id, &mut found) };
    given(result, found)
}

struct Views {
    manager: IUnknown,
    views: IUnknown,
    /// The desktops, in the registry's order.
    desktops: Vec<IUnknown>,
}

impl Views {
    /// Looked up anew each time: desktops come and go, and so may the
    /// shell that has them.
    fn open() -> Result<Views> {
        type Count = unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT;
        type Desktops = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
        type Id = unsafe extern "system" fn(*mut c_void, *mut GUID) -> HRESULT;
        let shell: IServiceProvider = unsafe {
            CoCreateInstance(
                &IMMERSIVE_SHELL,
                None,
                CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
            )
        }?;
        let manager = (MANAGERS.iter())
            .find_map(|id| service(&shell, &MANAGER_SERVICE, id).ok())
            .context("no interface known here")?;
        let known = crate::desktops::read().ids().to_vec();
        let mut count = 0;
        unsafe { method::<Count>(&manager, 3)(manager.as_raw(), &mut count) }.ok()?;
        ensure!(count as usize == known.len(), "{count} desktops told");
        let mut list = std::ptr::null_mut();
        let result = unsafe { method::<Desktops>(&manager, 7)(manager.as_raw(), &mut list) };
        let list: IObjectArray = given(result, list)?.cast()?;
        let mut desktops = Vec::new();
        for (i, known) in known.iter().enumerate() {
            let mut desktop = std::ptr::null_mut();
            let result = unsafe {
                (Interface::vtable(&list).GetAt)(list.as_raw(), i as u32, &DESKTOP, &mut desktop)
            };
            let desktop = given(result, desktop)?;
            let mut id = GUID::zeroed();
            unsafe { method::<Id>(&desktop, 4)(desktop.as_raw(), &mut id) }.ok()?;
            // A single desktop has no entry in the registry.
            if id != *known && *known != GUID::zeroed() {
                bail!("other desktops than in the registry");
            }
            desktops.push(desktop);
        }
        Ok(Views {
            manager,
            views: service(&shell, &VIEWS, &VIEWS)?,
            desktops,
        })
    }

    fn put(&self, window: HWND, desktop: usize) -> Result<()> {
        type View = unsafe extern "system" fn(*mut c_void, HWND, *mut *mut c_void) -> HRESULT;
        type Move = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT;
        let to = self.desktops.get(desktop).context("no such desktop")?;
        let mut view = std::ptr::null_mut();
        let found =
            unsafe { method::<View>(&self.views, 6)(self.views.as_raw(), window, &mut view) };
        let view = given(found, view).context("not a window of the shell's")?;
        unsafe {
            method::<Move>(&self.manager, 4)(self.manager.as_raw(), view.as_raw(), to.as_raw())
        }
        .ok()?;
        Ok(())
    }
}

/// Does something with the interfaces on a thread of its own: a call
/// waiting in the caller's apartment would deliver its events meanwhile.
fn with<T: Send + 'static>(act: impl FnOnce(Result<Views>) -> T + Send + 'static) -> Option<T> {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: LazyLock<Mutex<Option<Sender<Job>>>> = LazyLock::new(|| {
        let (tx, rx) = channel::<Job>();
        let run = move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            rx.into_iter().for_each(|job| job());
        };
        let spawned = std::thread::Builder::new()
            .name("paw-desktop-views".into())
            .spawn(run);
        Mutex::new(spawned.is_ok().then_some(tx))
    });
    let (tx, rx) = channel();
    let job: Job = Box::new(move || {
        let _ = tx.send(act(Views::open()));
    });
    let thread = THREAD.lock().unwrap_or_else(|e| e.into_inner()).clone();
    thread?.send(job).ok()?;
    // The system's shell may be busy or starting.
    rx.recv_timeout(Duration::from_millis(1000)).ok()
}

/// Whether windows can be moved. The shell may come later: a no is asked
/// again after a while.
pub fn possible() -> bool {
    const AGAIN: Duration = Duration::from_secs(5);
    static KNOWN: Mutex<Option<(bool, Instant)>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((yes, since)) = *known
        && (yes || since.elapsed() < AGAIN)
    {
        return yes;
    }
    let first = known.is_none();
    let yes = match with(|views| views.map(|_| ())) {
        Some(Ok(())) => true,
        Some(Err(err)) => {
            if first {
                log::info!("windows are not moved between desktops: {err:#}");
            }
            false
        }
        None => false,
    };
    *known = Some((yes, Instant::now()));
    yes
}

pub(crate) fn put(window: u64, desktop: usize) -> bool {
    match with(move |views| views?.put(crate::hwnd(window), desktop)) {
        Some(Ok(())) => true,
        Some(Err(err)) => {
            log::warn!("window {window:x} not moved to desktop {desktop}: {err:#}");
            false
        }
        None => false,
    }
}
