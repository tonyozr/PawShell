//! Startup programs run at a lowered priority so they do not compete with
//! what the user opens first. A job object collects them and everything they
//! start, so the normal priority can be given back to all of them once the
//! job stops using the processor.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList, QueryInformationJobObject,
};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetPriorityClass, NORMAL_PRIORITY_CLASS, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, SetPriorityClass,
};

const POLL: Duration = Duration::from_secs(5);
/// Never restored sooner than this, even if the programs are quiet.
const MIN_WAIT: Duration = Duration::from_secs(20);
/// Restored after this at the latest, however busy they are.
const MAX_WAIT: Duration = Duration::from_secs(180);
/// Quiet: under a tenth of one processor core.
const QUIET_SHARE: u32 = 10;
/// Consecutive quiet polls before the priority comes back.
const QUIET_POLLS: u32 = 3;

pub struct Group {
    job: HANDLE,
    /// Processes that could not join the job (already in a job that
    /// forbids it): restored on their own, their children are not.
    loose: Vec<u32>,
}

// A job handle is usable from any thread.
unsafe impl Send for Group {}

impl Group {
    pub fn new() -> Option<Self> {
        let job = unsafe { CreateJobObjectW(None, None) }.ok()?;
        Some(Self {
            job,
            loose: Vec::new(),
        })
    }

    /// Adds a (suspended) process, so its children are tracked too.
    pub fn adopt(&mut self, process: HANDLE, pid: u32) {
        if unsafe { AssignProcessToJobObject(self.job, process) }.is_err() {
            self.loose.push(pid);
        }
    }

    fn pids(&self) -> Vec<u32> {
        // The header (two counts) plus room for the ids, in pointer-sized
        // words as the structure is laid out.
        let mut buf = vec![0usize; 2 + 512];
        let ok = unsafe {
            QueryInformationJobObject(
                Some(self.job),
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (buf.len() * std::mem::size_of::<usize>()) as u32,
                None,
            )
        }
        .is_ok();
        let mut pids: Vec<u32> = Vec::new();
        if ok {
            let listed = (buf[1]).min(buf.len() - 2);
            pids.extend(buf[2..2 + listed].iter().map(|&p| p as u32));
        }
        pids.extend(self.loose.iter().copied().filter(|&p| is_running(p)));
        pids
    }

    /// Processor time the job has used so far (100 ns units), exited
    /// processes included.
    fn cpu_time(&self) -> Option<u64> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.job),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }
        .ok()?;
        Some((info.TotalUserTime + info.TotalKernelTime).max(0) as u64)
    }

    /// Gives the normal priority back to what still has the lowered one
    /// (a program that set its own priority is left alone).
    fn restore(&self) -> usize {
        let mut restored = 0;
        for pid in self.pids() {
            unsafe {
                let Ok(process) = OpenProcess(
                    PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                    false,
                    pid,
                ) else {
                    continue;
                };
                if GetPriorityClass(process) == BELOW_NORMAL_PRIORITY_CLASS.0
                    && SetPriorityClass(process, NORMAL_PRIORITY_CLASS).is_ok()
                {
                    restored += 1;
                }
                let _ = CloseHandle(process);
            }
        }
        restored
    }

    /// Waits on a background thread until the programs have settled, then
    /// restores their priority.
    pub fn restore_when_quiet(self) {
        let spawned = std::thread::Builder::new()
            .name("startup-priority".into())
            .spawn(move || self.wait_and_restore());
        if let Err(err) = spawned {
            log::warn!("startup: cannot watch the programs' load: {err}");
        }
    }

    fn wait_and_restore(self) {
        let begin = Instant::now();
        let mut last = self.cpu_time();
        let mut quiet = 0;
        loop {
            std::thread::sleep(POLL);
            let now = self.cpu_time();
            let used = match (last, now) {
                (Some(a), Some(b)) => b.saturating_sub(a),
                _ => 0,
            };
            last = now;
            let budget = POLL.as_nanos() as u64 / 100 / QUIET_SHARE as u64;
            quiet = if used <= budget { quiet + 1 } else { 0 };
            let elapsed = begin.elapsed();
            if self.pids().is_empty()
                || elapsed >= MAX_WAIT
                || (elapsed >= MIN_WAIT && quiet >= QUIET_POLLS)
            {
                break;
            }
        }
        let restored = self.restore();
        log::info!(
            "startup: normal priority back for {restored} process(es) after {:?}",
            begin.elapsed()
        );
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.job);
        }
    }
}

fn is_running(pid: u32) -> bool {
    use windows::Win32::Foundation::STILL_ACTIVE;
    use windows::Win32::System::Threading::GetExitCodeProcess;
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let alive = GetExitCodeProcess(process, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(process);
        alive
    }
}
