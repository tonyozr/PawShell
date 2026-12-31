//! Which program sends the keys and clicks a low-level hook sees.
//!
//! Windows tells a hook that input was injected, not by whom. But the call
//! that injects it (`SendInput`) does not return before the hooks have: while
//! our hook runs, the thread that made the call waits inside it, and the
//! system tells of a waiting thread which call it is in. So we look for the
//! thread that waits in that call. Only from inside the hook: a moment later
//! there is nothing to see.
//!
//! A program run as administrator does not let us ask; then it stays unknown.

use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::{OpenThread, THREAD_GET_CONTEXT};
use windows::core::{PCSTR, s, w};

/// All threads are looked through no more often: the hook must be quick.
const AGAIN: Duration = Duration::from_millis(200);

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationThread(
        thread: HANDLE,
        class: u32,
        info: *mut LastCall,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    fn NtQuerySystemInformation(class: u32, info: *mut u8, len: u32, returned: *mut u32) -> i32;
}

/// THREAD_LAST_SYSCALL_INFORMATION.
#[repr(C)]
#[derive(Default)]
struct LastCall {
    first_argument: usize,
    number: u16,
    wait_time: u64,
}

/// ThreadLastSystemCall: only of a thread that waits.
const LAST_CALL: u32 = 21;
/// SystemProcessInformation.
const PROCESSES: u32 = 5;

// Where things are in what the system tells of processes (64-bit).
const PROCESS_SIZE: usize = 0x100;
const PROCESS_THREADS: usize = 0x04;
const THREAD_SIZE: usize = 0x50;
const THREAD_PROCESS: usize = 0x28;
const THREAD_ID: usize = 0x30;
const THREAD_STATE: usize = 0x44;
const WAITING: u32 = 5;
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Sender {
    /// This process.
    Known(u32),
    /// Not to be found.
    Unknown,
    /// Not looked for: it was a moment ago.
    Skipped,
}

/// Whose input a low-level hook is being called for; to be asked from that
/// hook.
pub(crate) fn sender() -> Sender {
    thread_local! {
        /// The thread and process found last: usually it goes on.
        static LAST: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
        static LOOKED: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let calls = calls();
    if calls.is_empty() {
        return Sender::Unknown;
    }
    let (thread, process) = LAST.get();
    if thread != 0 && is_injecting(thread, calls) {
        return Sender::Known(process);
    }
    if LOOKED.get().is_some_and(|at| at.elapsed() < AGAIN) {
        return Sender::Skipped;
    }
    let found = (waiting_threads().into_iter()).find(|t| is_injecting(t.0, calls));
    LOOKED.set(Some(Instant::now()));
    LAST.set(found.unwrap_or_default());
    found.map_or(Sender::Unknown, |(_, process)| Sender::Known(process))
}

/// The numbers of the system calls that inject input: they change between
/// versions of Windows, so they are read from the code that makes them.
fn calls() -> &'static [u16] {
    static CALLS: OnceLock<Vec<u16>> = OnceLock::new();
    CALLS.get_or_init(|| {
        let names = [
            s!("NtUserSendInput"),
            s!("NtUserInjectKeyboardInput"),
            s!("NtUserInjectMouseInput"),
            s!("NtUserInjectGenericHidInput"),
        ];
        let calls: Vec<u16> = names.into_iter().filter_map(call_number).collect();
        if calls.is_empty() {
            log::warn!("activity: who sends keys will not be known");
        }
        calls
    })
}

#[cfg(target_arch = "x86_64")]
fn call_number(name: PCSTR) -> Option<u16> {
    unsafe {
        let module = GetModuleHandleW(w!("win32u.dll"))
            .or_else(|_| LoadLibraryW(w!("win32u.dll")))
            .ok()?;
        let code = GetProcAddress(module, name)? as *const [u8; 8];
        // mov r10, rcx; mov eax, <number>
        match code.read_unaligned() {
            [0x4C, 0x8B, 0xD1, 0xB8, a, b, 0, 0] => Some(u16::from_le_bytes([a, b])),
            _ => None,
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn call_number(_: PCSTR) -> Option<u16> {
    None
}

fn is_injecting(thread: u32, calls: &[u16]) -> bool {
    last_call(thread).is_some_and(|call| calls.contains(&call))
}

/// The system call a waiting thread is in.
fn last_call(thread: u32) -> Option<u16> {
    unsafe {
        let handle = OpenThread(THREAD_GET_CONTEXT, false, thread).ok()?;
        let mut last = LastCall::default();
        let len = size_of::<LastCall>() as u32;
        let status =
            NtQueryInformationThread(handle, LAST_CALL, &mut last, len, std::ptr::null_mut());
        let _ = CloseHandle(handle);
        (status >= 0).then_some(last.number)
    }
}

/// All threads that wait, with their processes.
fn waiting_threads() -> Vec<(u32, u32)> {
    let mut buffer: Vec<u64> = vec![0; 128 * 1024];
    let mut status = -1;
    for _ in 0..4 {
        let mut needed = 0u32;
        let len = (buffer.len() * 8) as u32;
        status = unsafe {
            NtQuerySystemInformation(PROCESSES, buffer.as_mut_ptr().cast(), len, &mut needed)
        };
        if status >= 0 {
            break;
        }
        // There may be more of them by then.
        buffer = vec![0; needed as usize / 8 + 16 * 1024];
    }
    if status < 0 {
        return Vec::new();
    }
    // Numbers there are aligned.
    let number = |at: usize| Some((buffer.get(at / 8)? >> (at % 8 * 8)) as u32);
    let mut threads = Vec::new();
    let mut process = 0usize;
    while let (Some(next), Some(count)) = (number(process), number(process + PROCESS_THREADS)) {
        for index in 0..count as usize {
            let thread = process + PROCESS_SIZE + index * THREAD_SIZE;
            let (Some(pid), Some(tid), Some(state)) = (
                number(thread + THREAD_PROCESS),
                number(thread + THREAD_ID),
                number(thread + THREAD_STATE),
            ) else {
                return threads;
            };
            if state == WAITING {
                threads.push((tid, pid));
            }
        }
        if next == 0 {
            break;
        }
        process += next as usize;
    }
    threads
}
