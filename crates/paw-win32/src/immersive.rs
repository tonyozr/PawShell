//! Windows' own immersive shell, hosted by PawShell the way Explorer hosts
//! it. It provides the services UWP (CoreWindow) apps need to start:
//! without it Settings, Calculator, Clock... fail with 0x80040900.
//!
//! Undocumented; found from Microsoft's public symbols:
//! - `CImmersiveShellBuilder` (twinui.pcshell.dll), CLSID
//!   c71c41f1-ddad-42dc-a8fc-f5bfc61df957. Its first interface
//!   (1c56b3e4-...) has, after IUnknown, `CreateImmersiveShellController(
//!   IImmersiveShellController**)`.
//! - `IImmersiveShellController` (windows.immersiveshell.serviceprovider.dll),
//!   after IUnknown: `Start()`, `Stop()`, `SetCreationBehavior(..)`.
//!
//! `Start` only works in the process owning the shell window
//! (`SetShellWindow`), and blocks until the components are up. Its
//! components need the IAM key, which the kernel generates on
//! `SetShellWindow` and hands only to that process (`AcquireIAMKey`).
//!
//! As explorer7 (github.com/world-windows-federation/explorer7) does, a
//! Taskman window (`SetTaskmanWindow`) receives the SHELLHOOK messages
//! about windows and passes them to `ImmersiveShellHookService`.

use std::ffi::c_void;

use anyhow::{Context as _, bail};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::IServiceProvider;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoGetClassObject, CoInitializeEx,
};
use windows::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    RegisterShellHookWindow, RegisterWindowMessageW, TranslateMessage, WINDOW_EX_STYLE, WNDCLASSW,
    WS_POPUP,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface, s, w};

const CLSID_IMMERSIVE_SHELL_BUILDER: GUID = GUID::from_u128(0xc71c41f1_ddad_42dc_a8fc_f5bfc61df957);
const CLSID_IMMERSIVE_SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
const IID_IMMERSIVE_SHELL_BUILDER: GUID = GUID::from_u128(0x1c56b3e4_e6ea_4ced_8a74_73b72c6bd435);
const SID_IMMERSIVE_SHELL_HOOK_SERVICE: GUID =
    GUID::from_u128(0x4624bd39_5fc3_44a8_a809_163a836e9031);
const IID_IMMERSIVE_SHELL_HOOK_SERVICE: GUID =
    GUID::from_u128(0x914d9b3a_5e53_4e14_bbba_46062acb35a4);
/// HSHELL_ codes as explorer7 treats them: 12 also sets the serialization
/// target window, 0x32 is not passed on.
const HSHELL_SERIALIZATION_TARGET: usize = 12;
const HSHELL_NOT_FORWARDED: usize = 0x32;

type CreateController = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT;
type Start = unsafe extern "system" fn(*mut c_void) -> HRESULT;

/// The `index`th method of a COM object's vtable.
unsafe fn method<T: Copy>(object: *mut c_void, index: usize) -> T {
    unsafe {
        let vtable = *(object as *const *const usize);
        std::mem::transmute_copy(&*vtable.add(index))
    }
}

/// Starts the immersive shell on a thread of its own, kept for the life of
/// the process. Call after `SetShellWindow`.
///
/// When it fails at startup, the immersive shell ends the process on
/// purpose (twinui's critical failure handler; Explorer is then simply
/// restarted). So a marker file in `state_dir`, `immersive-starting`, is
/// written before starting and removed once it has run for a while (two
/// minutes) or the process ends on its own (`exiting`). Only pawsession,
/// which sees how the process ended, judges it (`judge_exit`): a crash
/// (an NTSTATUS error, as a fail-fast gives) while the marker was there
/// is counted in `immersive-failed`, and the immersive shell is skipped
/// for a while that grows with each crash in a row (`backoff`): a retry at
/// every start took the X server and its clients down each time. It is
/// tried again sooner when Windows changes it (twinui.pcshell.dll, whose
/// identity the record keeps) or PawShell works around more
/// (`WORKAROUNDS`); a start that lasts clears the record. Any other end
/// (signing out, a restart, the process killed) counts for nothing.
/// Restarting PawShell by hand (`forget_failures`) or deleting
/// `immersive-failed` tries again at once. What the system's
/// components report goes to `immersive-debug.log` there, written as it
/// comes so that it survives such an end.
/// How long the immersive shell must run without ending the process
/// before it is started again next time.
/// (Its known fail-fast came 65 s after the start.)
const IMMERSIVE_TRUSTED_AFTER: std::time::Duration = std::time::Duration::from_secs(120);

/// The marker of the running attempt, for `exiting`.
static MARKER: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// The immersive shell was started in this process: see `end_process`.
static HOSTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ends the process with `code`, without hanging in the immersive shell's
/// teardown.
///
/// `ExitProcess` first ends every other thread, then runs the DLLs' detach
/// code. SnapLayout.dll's (loaded by twinui) destroys a static tile
/// collection whose destructor (TileDataRepository's
/// `UnregisterForStateRepositoryEvents`) queues a task on the MTA pool and
/// waits for it: no thread is left to run it, so the process hung forever
/// in `LdrShutdownProcess` (seen on Restart PawShell). Once the immersive
/// shell was hosted, the process is ended by `TerminateProcess`, which skips
/// the detach code; the system frees what it held anyway.
pub fn end_process(code: i32) -> ! {
    exiting();
    log::logger().flush();
    if HOSTED.load(std::sync::atomic::Ordering::SeqCst) {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    }
    std::process::exit(code)
}

/// Call when the process ends on its own (Restart PawShell, Quit): the
/// immersive shell did not take it down, so it is started next time.
pub fn exiting() {
    if let Some(marker) = MARKER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = std::fs::remove_file(marker);
    }
}

/// Called by pawsession when PawShell has ended, with its exit code: a
/// crash during the immersive shell's start (the marker still there)
/// marks it failed; any other end clears the marker.
pub fn judge_exit(state_dir: &std::path::Path, code: Option<i32>) {
    let marker = state_dir.join("immersive-starting");
    if !marker.exists() {
        return;
    }
    // NTSTATUS errors: 0xC0000409, 0xC000027B (fail-fast), 0xC0000005...
    let crashed = code.is_some_and(|c| (c as u32) & 0xF000_0000 == 0xC000_0000);
    if crashed {
        let failed = state_dir.join(FAILED);
        let windows_part = std::fs::read_to_string(&marker).unwrap_or_default();
        let crashes = Failures::read(&failed)
            .filter(|f| f.windows_part == windows_part.trim())
            .map_or(1, |f| f.crashes + 1);
        let record = Failures {
            windows_part: windows_part.trim().to_string(),
            crashes,
            last: now_secs(),
        };
        let _ = std::fs::write(&failed, record.to_string());
        log::warn!(
            "PawShell crashed while the immersive shell was starting ({crashes} in a row): \
             it is skipped for {:?}",
            backoff(crashes)
        );
    }
    let _ = std::fs::remove_file(&marker);
}

/// The record of starts that took the process down.
const FAILED: &str = "immersive-failed";

/// Forgets the crashes: the next start tries the immersive shell (Restart
/// PawShell by hand).
pub fn forget_failures(state_dir: &std::path::Path) {
    let _ = std::fs::remove_file(state_dir.join(FAILED));
}

/// How long the immersive shell is skipped after `crashes` crashes in a
/// row: ten minutes, then an hour, then a day.
fn backoff(crashes: u32) -> std::time::Duration {
    let minutes = match crashes {
        0 => 0,
        1 => 10,
        2 => 60,
        _ => 24 * 60,
    };
    std::time::Duration::from_secs(minutes * 60)
}

/// What `immersive-failed` holds: the Windows part it crashed with, how
/// many crashes in a row, and when the last was (Unix seconds).
struct Failures {
    windows_part: String,
    crashes: u32,
    last: u64,
}

impl Failures {
    fn read(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut lines = text.lines();
        Some(Self {
            windows_part: lines.next()?.trim().to_string(),
            crashes: lines
                .next()
                .and_then(|l| l.trim().parse().ok())
                .unwrap_or(1),
            last: lines
                .next()
                .and_then(|l| l.trim().parse().ok())
                .unwrap_or(0),
        })
    }
}

impl std::fmt::Display for Failures {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f, "{}\n{}\n{}", self.windows_part, self.crashes, self.last)
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn start(state_dir: std::path::PathBuf) {
    let marker = state_dir.join("immersive-starting");
    let failed = state_dir.join(FAILED);
    let windows_part = twinui_identity();
    if let Some(record) = Failures::read(&failed) {
        if record.windows_part != windows_part {
            // Windows or PawShell changed since: a fresh start.
            let _ = std::fs::remove_file(&failed);
        } else {
            let wait = backoff(record.crashes).as_secs();
            let since = now_secs().saturating_sub(record.last);
            if since < wait {
                log::warn!(
                    "immersive shell skipped for {} more min: it ended the process \
                     {} time(s) in a row ({windows_part}; see {}; delete {} to try now)",
                    (wait - since).div_ceil(60),
                    record.crashes,
                    state_dir.join("immersive-debug.log").display(),
                    failed.display()
                );
                return;
            }
            log::info!(
                "immersive shell tried again after {} crash(es)",
                record.crashes
            );
        }
    }
    let _ = std::fs::write(&marker, &windows_part);
    HOSTED.store(true, std::sync::atomic::Ordering::SeqCst);
    *MARKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(marker.clone());
    no_widgets_prelaunch();
    let debug_log = state_dir.join("immersive-debug.log");
    std::thread::Builder::new()
        .name("paw-immersive".into())
        .spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            let provided = unsafe {
                CoGetClassObject::<IUnknown>(&CLSID_IMMERSIVE_SHELL, CLSCTX_LOCAL_SERVER, None)
            };
            if provided.is_ok() {
                log::info!("immersive shell already provided (Explorer); not starting ours");
                let _ = std::fs::remove_file(&marker);
                return;
            }
            let started = std::time::Instant::now();
            let capture = DebugCapture::install(&debug_log);
            if let Err(err) = create_taskman_window() {
                log::warn!("Taskman window: {err:#}");
            }
            let result = run();
            // Its components start on a thread of their own: give them a
            // moment, then see whether the shell is reachable.
            std::thread::sleep(std::time::Duration::from_secs(3));
            log::info!(
                "immersive shell reachable: {}",
                unsafe {
                    CoGetClassObject::<IUnknown>(&CLSID_IMMERSIVE_SHELL, CLSCTX_LOCAL_SERVER, None)
                }
                .map(|_| "yes".to_string())
                .unwrap_or_else(|e| e.to_string())
            );
            match &result {
                Ok(()) => log::info!("immersive shell started in {:?}", started.elapsed()),
                Err(err) => log::error!("immersive shell: {err:#}"),
            }
            // Its components can still end the process well after the
            // start (a fail-fast in twinui about a minute later has been
            // seen, at every start): only after a quiet while is it trusted
            // for the next start. The marker and the debug capture stay
            // until then, on a thread of their own (this one must pump).
            std::thread::Builder::new()
                .name("paw-immersive-watch".into())
                .spawn(move || {
                    std::thread::sleep(IMMERSIVE_TRUSTED_AFTER);
                    drop(capture);
                    let _ = std::fs::remove_file(&marker);
                    let _ = std::fs::remove_file(&failed);
                    log::info!("immersive shell stable for {IMMERSIVE_TRUSTED_AFTER:?}");
                })
                .ok();
            if result.is_err() {
                return;
            }
            // The thread that started it keeps pumping messages.
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .ok();
}

/// What identifies the Windows part that fails: twinui.pcshell.dll's size
/// and modification time (an update replaces it).
/// Raised when PawShell works around a cause of the immersive shell ending
/// the process: an attempt that failed with an older one is tried again.
const WORKAROUNDS: u32 = 2;

fn twinui_identity() -> String {
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let dll = std::path::Path::new(&system)
        .join("System32")
        .join("twinui.pcshell.dll");
    match std::fs::metadata(&dll) {
        Ok(meta) => {
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!(
                "twinui.pcshell.dll {} bytes, modified {modified}; workarounds {WORKAROUNDS}",
                meta.len()
            )
        }
        Err(_) => "twinui.pcshell.dll missing".into(),
    }
}

fn run() -> anyhow::Result<()> {
    let redirected = crate::window_bands::redirect();
    debug_line(&format!("window bands: {redirected} import(s) redirected"));
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let builder: IUnknown =
            CoCreateInstance(&CLSID_IMMERSIVE_SHELL_BUILDER, None, CLSCTX_INPROC_SERVER)
                .context("creating the immersive shell builder")?;
        let mut creator: *mut c_void = std::ptr::null_mut();
        builder
            .query(&IID_IMMERSIVE_SHELL_BUILDER, &mut creator)
            .ok()
            .context("builder interface")?;
        let mut controller: *mut c_void = std::ptr::null_mut();
        let hr = method::<CreateController>(creator, 3)(creator, &mut controller);
        // Balance the query; the builder itself is released at return.
        drop(IUnknown::from_raw(creator));
        hr.ok().context("creating the controller")?;
        if controller.is_null() {
            bail!("no controller");
        }
        method::<Start>(controller, 3)(controller)
            .ok()
            .context("starting")?;
        // The controller lives as long as the process: not released.
        Ok(())
    }
}

thread_local! {
    static SHELLHOOK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// IImmersiveShellHookService, once the immersive shell provides it.
    static HOOK_SERVICE: std::cell::Cell<*mut c_void> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    /// When looking it up last failed: retried at most every few seconds.
    static HOOK_SERVICE_MISSED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// The Taskman window: registered with `SetTaskmanWindow` and as a shell
/// hook window, on this (the immersive) thread.
fn create_taskman_window() -> anyhow::Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(taskman_proc),
            hInstance: instance.into(),
            lpszClassName: w!("TaskmanWndClass"),
            ..Default::default()
        };
        RegisterClassW(&class);
        SHELLHOOK.with(|h| h.set(RegisterWindowMessageW(w!("SHELLHOOK"))));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("TaskmanWndClass"),
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let user32 = GetModuleHandleW(w!("user32.dll"))?;
        let set_taskman =
            GetProcAddress(user32, s!("SetTaskmanWindow")).context("SetTaskmanWindow missing")?;
        let set_taskman: unsafe extern "system" fn(HWND) -> BOOL = std::mem::transmute(set_taskman);
        if !set_taskman(hwnd).as_bool() {
            bail!("SetTaskmanWindow refused");
        }
        if !RegisterShellHookWindow(hwnd).as_bool() {
            bail!("RegisterShellHookWindow refused");
        }
        Ok(())
    }
}

/// The immersive shell's IImmersiveShellHookService, looked up once
/// available.
fn hook_service() -> Option<*mut c_void> {
    let cached = HOOK_SERVICE.with(|s| s.get());
    if !cached.is_null() {
        return Some(cached);
    }
    if HOOK_SERVICE_MISSED
        .with(|m| m.get())
        .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(5))
    {
        return None;
    }
    HOOK_SERVICE_MISSED.with(|m| m.set(Some(std::time::Instant::now())));
    unsafe {
        let shell: IServiceProvider = CoCreateInstance(
            &CLSID_IMMERSIVE_SHELL,
            None,
            CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
        )
        .ok()?;
        let mut service: *mut c_void = std::ptr::null_mut();
        (Interface::vtable(&shell).QueryService)(
            Interface::as_raw(&shell),
            &SID_IMMERSIVE_SHELL_HOOK_SERVICE,
            &IID_IMMERSIVE_SHELL_HOOK_SERVICE,
            &mut service,
        )
        .ok()
        .ok()?;
        HOOK_SERVICE.with(|s| s.set(service));
        (!service.is_null()).then_some(service)
    }
}

unsafe extern "system" fn taskman_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // The session ends for good: go at once (see `end_process`), whichever
    // of our windows hears of it first.
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_ENDSESSION && w.0 != 0 {
        end_process(crate::session::SESSION_END_EXIT_CODE);
    }
    let shellhook = SHELLHOOK.with(|h| h.get());
    if shellhook != 0
        && msg == shellhook
        && let Some(service) = hook_service()
    {
        // IImmersiveShellHookService: PostShellHookMessage is slot 5,
        // SetTargetWindowForSerialization slot 6.
        type Post = unsafe extern "system" fn(*mut c_void, WPARAM, LPARAM) -> HRESULT;
        type Target = unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT;
        unsafe {
            if w.0 == HSHELL_SERIALIZATION_TARGET {
                let _ = method::<Target>(service, 6)(service, HWND(l.0 as *mut _));
            }
            if w.0 != HSHELL_NOT_FORWARDED {
                let _ = method::<Post>(service, 5)(service, w, l);
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

/// While alive, copies what the process writes with OutputDebugString (the
/// system's components report their failures that way) into our log.
/// OutputDebugString raises DBG_PRINTEXCEPTION_(WIDE_)C, which a vectored
/// handler sees first, debugger or not.
struct DebugCapture(*mut c_void);

// The handle of a process-wide vectored handler: removable from any thread.
unsafe impl Send for DebugCapture {}

static CAPTURED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const DBG_PRINTEXCEPTION_C: i32 = 0x4001_0006;
const DBG_PRINTEXCEPTION_WIDE_C: i32 = 0x4001_000A;
const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

static DEBUG_FILE: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

/// Writes a line to the debug file, if one is open: unlike the log, it is
/// on disk before the next line runs.
pub(crate) fn debug_line(line: &str) {
    if let Ok(mut file) = DEBUG_FILE.try_lock()
        && let Some(file) = file.as_mut()
    {
        use std::io::Write as _;
        let _ = writeln!(file, "{line}");
    }
}

impl DebugCapture {
    fn install(file: &std::path::Path) -> Self {
        if let Ok(file) = std::fs::File::create(file) {
            *DEBUG_FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
        }
        // The system's components only report failures while a debugger
        // is attached (IsDebuggerPresent, i.e. the PEB's BeingDebugged):
        // pretend one is, for as long as we capture.
        unsafe { set_being_debugged(true) };
        DebugCapture(unsafe { AddVectoredExceptionHandler(1, Some(debug_output)) })
    }
}

impl Drop for DebugCapture {
    fn drop(&mut self) {
        unsafe { set_being_debugged(false) };
        if !self.0.is_null() {
            unsafe { RemoveVectoredExceptionHandler(self.0) };
        }
    }
}

/// Sets the PEB's BeingDebugged flag of this process.
unsafe fn set_being_debugged(on: bool) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let peb: *mut u8;
        std::arch::asm!("mov {}, gs:[0x60]", out(reg) peb, options(nostack, readonly, preserves_flags));
        *peb.add(2) = on as u8;
    }
    let _ = on;
}

unsafe extern "system" fn debug_output(info: *mut EXCEPTION_POINTERS) -> i32 {
    unsafe {
        let record = &*(*info).ExceptionRecord;
        let code = record.ExceptionCode.0;
        if record.NumberParameters >= 2 {
            let len = record.ExceptionInformation[0];
            let ptr = record.ExceptionInformation[1];
            if code == DBG_PRINTEXCEPTION_WIDE_C && ptr != 0 && len > 0 {
                let text =
                    std::slice::from_raw_parts(ptr as *const u16, len.saturating_sub(1).min(4096));
                if let Ok(mut file) = DEBUG_FILE.try_lock()
                    && let Some(file) = file.as_mut()
                {
                    use std::io::Write as _;
                    let _ = writeln!(file, "{}", String::from_utf16_lossy(text).trim_end());
                }
                if CAPTURED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
                    log::info!(
                        "debug output: {}",
                        String::from_utf16_lossy(text).trim_end()
                    );
                }
            } else if code == DBG_PRINTEXCEPTION_C && ptr != 0 && len > 0 {
                let text =
                    std::slice::from_raw_parts(ptr as *const u8, len.saturating_sub(1).min(4096));
                // The wide variant was already logged when it falls back to this one.
                let _ = text;
            }
        }
        EXCEPTION_CONTINUE_SEARCH
    }
}

/// Redirects the immersive shell's window-band calls (done by `start`
/// too); returns how many imports were redirected. For checks.
pub fn redirect_window_bands() -> usize {
    crate::window_bands::redirect()
}

/// The widgets board (twinui's DashboardManager) prelaunches its app a
/// minute after the desktop is ready (`Dsh\PrelaunchDelay`), first asking
/// the taskbar, Explorer's, for the monitors. Without Explorer that never
/// answers, the request fails, and twinui ends the process (a fail-fast
/// from a `fire_and_forget` coroutine, `VerifyAndActivateAppAsync`): seen
/// in every crash dump. Prelaunch off, it is not tried; the board still
/// opens when asked, only a little slower.
fn no_widgets_prelaunch() {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
    };
    use windows::core::w;
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Dsh");
    let name = w!("IsPrelaunchEnabled");
    let mut value = 0u32;
    let mut len = 4u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    if read.is_ok() && value == 0 {
        return;
    }
    let zero = 0u32.to_le_bytes();
    let written = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            name,
            REG_DWORD.0,
            Some(zero.as_ptr() as *const _),
            4,
        )
    };
    log::info!("widgets prelaunch turned off (it ends the process without Explorer): {written:?}");
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn crashes_count_up_and_a_lasting_end_counts_nothing() {
        let dir = std::env::temp_dir().join(format!("paw-immersive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("immersive-starting");
        let failed = dir.join(FAILED);
        let _ = std::fs::remove_file(&failed);
        // Killed or signed out: nothing recorded.
        std::fs::write(&marker, "twinui x").unwrap();
        judge_exit(&dir, Some(-1));
        assert!(!marker.exists() && !failed.exists());
        // Two fail-fasts in a row with the same Windows part.
        for n in 1..=2 {
            std::fs::write(&marker, "twinui x").unwrap();
            judge_exit(&dir, Some(0xC000_027Bu32 as i32));
            let record = Failures::read(&failed).unwrap();
            assert_eq!(
                (record.windows_part.as_str(), record.crashes),
                ("twinui x", n)
            );
        }
        // Another Windows part starts the count again.
        std::fs::write(&marker, "twinui y").unwrap();
        judge_exit(&dir, Some(0xC000_0409u32 as i32));
        assert_eq!(Failures::read(&failed).unwrap().crashes, 1);
        assert!(backoff(1) < backoff(2) && backoff(2) < backoff(3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
